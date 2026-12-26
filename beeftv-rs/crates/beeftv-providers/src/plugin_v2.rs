//! 纯 Rust `beeftv.plugin/v2` 声明式协议解释器（对齐原 Go `backend/internal/protocol/expression.go` 与 `manifest.go`）。
//!
//! 无需将声明式 JSON 协议降级成占位 JS 脚本，直接原生求值：
//! - 表达式算子：`$ref`, `$literal`, `$coalesce`, `$default`, `$concat`, `$concatArrays`,
//!   `$map`, `$flatMap`, `$filter`, `$indexObject`, `$first`, `$last`, `$at`, `$len`, `$split`,
//!   `$if`, `$switch`, `$omitEmpty`, `$lower`, `$upper`, `$trim`, `$toString`, `$toInt`, `$toFloat`,
//!   `$toBool`, `$dataMime`, `$dataPayload`, `$json`, `$merge`, `$sortByOrder`, `$add`, `$multiply`,
//!   `$divide`, `$min`, `$max`, `$ceilStep`, `$eq`, `$ne`, `$gt`, `$gte`, `$lt`, `$lte`, `$in`,
//!   `$and`, `$or`, `$not`
//! - 鉴权驱动：`bearer` / `header` / `query` / `jwt-hs256`（缺失 `secretKey` 显式报错）

use crate::cloud_sign;
use crate::plugin_runtime::{
    MediaOutput, PluginFilePart, PluginHttpRequest, PluginPollOutcome, PluginRuntimeError,
    PluginSubmitOutcome,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Number, Value};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2AuthSpec {
    #[serde(rename = "type", default)]
    pub auth_type: String,
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub secret_field: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub username: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2ValidationSpec {
    #[serde(default)]
    pub assert: Value,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2VariableSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2FilePartSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub source: Value,
    #[serde(default)]
    pub filename: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2OperationSpec {
    #[serde(default = "default_post_method")]
    pub method: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub path_template: Option<Value>,
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub content_type_template: Option<Value>,
    #[serde(default)]
    pub headers: Option<Map<String, Value>>,
    #[serde(default)]
    pub query: Option<Map<String, Value>>,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub fields: Option<Map<String, Value>>,
    #[serde(default)]
    pub files: Vec<V2FilePartSpec>,
}

fn default_post_method() -> String {
    "POST".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2ResponseSpec {
    #[serde(default)]
    pub task_id: Option<Value>,
    #[serde(default)]
    pub task_id_paths: Vec<String>,
    #[serde(default)]
    pub status: Option<Value>,
    #[serde(default)]
    pub status_paths: Vec<String>,
    #[serde(default)]
    pub message: Option<Value>,
    #[serde(default)]
    pub message_paths: Vec<String>,
    #[serde(default)]
    pub images: Option<Value>,
    #[serde(default)]
    pub videos: Option<Value>,
    #[serde(default)]
    pub audios: Option<Value>,
    #[serde(default)]
    pub result_url_paths: Vec<String>,
    #[serde(default)]
    pub error_paths: Vec<String>,
    #[serde(default)]
    pub success_codes: Vec<Value>,
    #[serde(default)]
    pub result_kind: String,
    #[serde(default)]
    pub binary_payload: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2ProviderSpec {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub auth: Option<V2AuthSpec>,
    #[serde(default)]
    pub variables: Vec<V2VariableSpec>,
    #[serde(default)]
    pub validations: Vec<V2ValidationSpec>,
    #[serde(default)]
    pub create: Option<V2OperationSpec>,
    #[serde(default)]
    pub poll: Option<V2OperationSpec>,
    #[serde(default)]
    pub cancel: Option<V2OperationSpec>,
    #[serde(default)]
    pub result: Option<V2OperationSpec>,
    #[serde(default)]
    pub response: Option<V2ResponseSpec>,
}

impl V2ProviderSpec {
    pub fn primary_kind(&self) -> String {
        self.capabilities
            .first()
            .cloned()
            .unwrap_or_else(|| "multi".to_string())
    }
}

/// 从 `manifest.json` 文本解析所有 `contributes.providers[*]`。
pub fn parse_v2_manifest_providers(manifest_json: &str) -> Result<Vec<(String, String, V2ProviderSpec)>, PluginRuntimeError> {
    let val: Value = serde_json::from_str(manifest_json)
        .map_err(|e| PluginRuntimeError::InvalidOutput(format!("manifest 解析失败: {e}")))?;
    let is_v2 = val
        .get("apiVersion")
        .and_then(Value::as_str)
        .is_some_and(|v| v.starts_with("beeftv.plugin/"));
    if !is_v2 {
        return Err(PluginRuntimeError::InvalidOutput("不是 beeftv.plugin/v2 清单".to_string()));
    }
    let version = val
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("2.0.0")
        .to_string();
    let pkg_name = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let providers = val
        .pointer("/contributes/providers")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginRuntimeError::InvalidOutput("缺少 contributes.providers".to_string()))?;

    let mut out = Vec::with_capacity(providers.len());
    for item in providers {
        let spec: V2ProviderSpec = serde_json::from_value(item.clone())
            .map_err(|e| PluginRuntimeError::InvalidOutput(format!("provider 定义无效: {e}")))?;
        if spec.id.trim().is_empty() {
            continue;
        }
        let name = if spec.label.trim().is_empty() {
            if pkg_name.trim().is_empty() {
                spec.id.clone()
            } else {
                pkg_name.clone()
            }
        } else {
            spec.label.clone()
        };
        out.push((name, version.clone(), spec));
    }
    Ok(out)
}

/// 根据 `V2AuthSpec` 应用鉴权到请求头或 query（支持 `bearer` / `header` / `query` / `jwt-hs256`）。
pub fn apply_v2_auth(
    auth: Option<&V2AuthSpec>,
    api_key: &str,
    secret_key: &str,
    headers: &mut BTreeMap<String, String>,
    query: &mut Vec<(String, String)>,
) -> Result<(), PluginRuntimeError> {
    let Some(spec) = auth else {
        if !api_key.trim().is_empty() {
            headers
                .entry("Authorization".to_string())
                .or_insert_with(|| format!("Bearer {}", api_key.trim()));
        }
        return Ok(());
    };
    let kind = spec.auth_type.trim().to_ascii_lowercase();
    match kind.as_str() {
        "" | "bearer" => {
            if !api_key.trim().is_empty() {
                let prefix = if spec.prefix.is_empty() {
                    "Bearer"
                } else {
                    spec.prefix.trim()
                };
                headers.insert(
                    "Authorization".to_string(),
                    format!("{prefix} {}", api_key.trim()),
                );
            }
        }
        "header" => {
            if !api_key.trim().is_empty() {
                let header_name = if spec.header.trim().is_empty() {
                    "X-API-Key"
                } else {
                    spec.header.trim()
                };
                let value = if spec.prefix.trim().is_empty() {
                    api_key.trim().to_string()
                } else {
                    format!("{} {}", spec.prefix.trim(), api_key.trim())
                };
                headers.insert(header_name.to_string(), value);
            }
        }
        "query" => {
            if !api_key.trim().is_empty() {
                let param = if spec.query.trim().is_empty() {
                    "api_key"
                } else {
                    spec.query.trim()
                };
                query.push((param.to_string(), api_key.trim().to_string()));
            }
        }
        "jwt-hs256" => {
            if api_key.trim().is_empty() {
                return Err(PluginRuntimeError::Auth("jwt-hs256 鉴权缺少 apiKey".to_string()));
            }
            if secret_key.trim().is_empty() {
                return Err(PluginRuntimeError::Auth(
                    "jwt-hs256 鉴权缺少 secretKey，请在渠道配置中填写".to_string(),
                ));
            }
            let token = sign_hs256_jwt(api_key.trim(), secret_key.trim())?;
            headers.insert("Authorization".to_string(), format!("Bearer {token}"));
        }
        "anthropic" => {
            if api_key.trim().is_empty() {
                return Err(PluginRuntimeError::Auth(
                    "anthropic 鉴权缺少 apiKey".to_string(),
                ));
            }
            headers.insert("x-api-key".to_string(), api_key.trim().to_string());
            headers
                .entry("anthropic-version".to_string())
                .or_insert_with(|| "2023-06-01".to_string());
        }
        "google-api-key" => {
            if api_key.trim().is_empty() {
                return Err(PluginRuntimeError::Auth(
                    "google-api-key 鉴权缺少 apiKey".to_string(),
                ));
            }
            headers.insert("x-goog-api-key".to_string(), api_key.trim().to_string());
        }
        "aws-sigv4" | "tc3" | "volcengine-v4" => {
            if api_key.trim().is_empty() || secret_key.trim().is_empty() {
                return Err(PluginRuntimeError::Auth(format!(
                    "{kind} 鉴权需要同时提供 apiKey 与 secretKey"
                )));
            }
            if kind == "volcengine-v4" && spec.service.trim().is_empty() {
                return Err(PluginRuntimeError::Auth(
                    "volcengine-v4 鉴权缺少 service 定义".to_string(),
                ));
            }
        }
        "none" => {}
        other => {
            return Err(PluginRuntimeError::Auth(format!(
                "暂不支持的插件鉴权驱动: {other}"
            )));
        }
    }
    Ok(())
}

/// 对需要完整请求体与 URL 参与签名的云厂商驱动（`aws-sigv4` / `tc3` / `volcengine-v4`）执行签名。
pub fn apply_v2_request_signing(
    auth: Option<&V2AuthSpec>,
    api_key: &str,
    secret_key: &str,
    method: &str,
    endpoint_url: &str,
    headers: &mut HeaderMap,
    body: &[u8],
) -> Result<(), PluginRuntimeError> {
    let Some(spec) = auth else {
        return Ok(());
    };
    let kind = spec.auth_type.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "aws-sigv4" | "tc3" | "volcengine-v4") {
        return Ok(());
    }
    let url = Url::parse(endpoint_url)
        .map_err(|_| PluginRuntimeError::Auth("请求地址无效，无法计算云签名".to_string()))?;
    let now = Utc::now();
    let res = match kind.as_str() {
        "aws-sigv4" => cloud_sign::sign_aws_sigv4(
            method,
            &url,
            headers,
            body,
            api_key,
            secret_key,
            &spec.service,
            &spec.region,
            now,
        ),
        "tc3" => cloud_sign::sign_tc3(
            method,
            &url,
            headers,
            body,
            api_key,
            secret_key,
            &spec.service,
            &spec.region,
            now,
        ),
        "volcengine-v4" => cloud_sign::sign_volcengine_v4(
            method,
            &url,
            headers,
            body,
            api_key,
            secret_key,
            &spec.service,
            &spec.region,
            now,
        ),
        _ => Ok(()),
    };
    res.map_err(PluginRuntimeError::Auth)
}

/// 生成标准 Kling 风格 HS256 JWT（Base64URL 无填充，1:1 对齐 Go `base64.RawURLEncoding`）。
pub fn sign_hs256_jwt(access_key: &str, secret_key: &str) -> Result<String, PluginRuntimeError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| PluginRuntimeError::Auth("系统时间异常".to_string()))?
        .as_secs();
    let header = json!({ "alg": "HS256", "typ": "JWT" });
    let payload = json!({
        "iss": access_key,
        "exp": now + 1800,
        "nbf": now.saturating_sub(5),
    });
    let h_b64 = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let p_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    let signing_input = format!("{h_b64}.{p_b64}");

    let mut mac = Hmac::<Sha256>::new_from_slice(secret_key.as_bytes())
        .map_err(|_| PluginRuntimeError::Auth("JWT 密钥无效".to_string()))?;
    mac.update(signing_input.as_bytes());
    let sig = mac.finalize().into_bytes();
    let s_b64 = URL_SAFE_NO_PAD.encode(sig);
    Ok(format!("{signing_input}.{s_b64}"))
}

fn parse_json_i64(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok().or_else(|| s.trim().parse::<f64>().ok().map(|f| f as i64)),
        _ => None,
    }
}

fn parse_json_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn parse_json_bool(val: &Value) -> Option<bool> {
    match val {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn normalize_reference_media_array(items: &[Value]) -> Value {
    let mut normalized = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            Value::Object(map) => {
                let mut obj = map.clone();
                let resolved_val = ["value", "url", "dataUrl"]
                    .iter()
                    .find_map(|k| {
                        obj.get(*k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                    });
                if let Some(ref val) = resolved_val {
                    if obj
                        .get("value")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        obj.insert("value".to_string(), json!(val));
                    }
                    if obj
                        .get("url")
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        obj.insert("url".to_string(), json!(val));
                    }
                }
                if obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                    && let Some(mime) = obj
                        .get("mime_type")
                        .or_else(|| obj.get("type"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                {
                    obj.insert("mimeType".to_string(), json!(mime));
                }
                if obj
                    .get("filename")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                    && let Some(fname) = obj
                        .get("fileName")
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                {
                    obj.insert("filename".to_string(), json!(fname));
                }
                if obj
                    .get("role")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    obj.insert("role".to_string(), json!("reference"));
                }
                obj.entry("order".to_string()).or_insert_with(|| json!(idx));
                normalized.push(Value::Object(obj));
            }
            Value::String(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    normalized.push(json!({
                        "value": trimmed,
                        "url": trimmed,
                        "role": "reference",
                        "order": idx,
                    }));
                }
            }
            _ => {}
        }
    }
    Value::Array(normalized)
}

fn project_frontend_config_into_request(request: &mut Map<String, Value>, input_obj: &Map<String, Value>) {
    if let Some(cfg) = input_obj.get("config").and_then(Value::as_object) {
        if !request.contains_key("duration")
            && let Some(secs) = cfg.get("videoSeconds").and_then(parse_json_i64)
        {
            request.insert("duration".to_string(), json!(secs));
        }
        if !request.contains_key("aspectRatio")
            && let Some(size) = cfg.get("size").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            request.insert("aspectRatio".to_string(), json!(size));
        }
        if !request.contains_key("resolution")
            && let Some(res) = cfg.get("vquality").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            request.insert("resolution".to_string(), json!(res));
        }
        if !request.contains_key("quality")
            && let Some(q) = cfg.get("quality").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            request.insert("quality".to_string(), json!(q));
        }
        if !request.contains_key("count")
            && let Some(cnt) = cfg.get("count").and_then(parse_json_i64)
        {
            request.insert("count".to_string(), json!(cnt));
            request.entry("n".to_string()).or_insert_with(|| json!(cnt));
        }
        let gen_audio = cfg.get("videoGenerateAudio").and_then(parse_json_bool);
        if !request.contains_key("generateAudio")
            && let Some(ga) = gen_audio
        {
            request.insert("generateAudio".to_string(), json!(ga));
        }
        let watermark = cfg.get("videoWatermark").and_then(parse_json_bool);
        if !request.contains_key("watermark")
            && let Some(wm) = watermark
        {
            request.insert("watermark".to_string(), json!(wm));
        }
        if !request.contains_key("voice")
            && let Some(v) = cfg.get("audioVoice").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            request.insert("voice".to_string(), json!(v));
        }
        if !request.contains_key("format")
            && let Some(f) = cfg.get("audioFormat").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            request.insert("format".to_string(), json!(f));
        }
        if !request.contains_key("speed")
            && let Some(sp) = cfg.get("audioSpeed").and_then(parse_json_f64)
        {
            request.insert("speed".to_string(), json!(sp));
        }
        let extra = request
            .entry("extra".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(extra_map) = extra.as_object_mut() {
            if !extra_map.contains_key("aspectRatio")
                && let Some(size) = cfg.get("size").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            {
                extra_map.insert("aspectRatio".to_string(), json!(size));
            }
            if !extra_map.contains_key("generateAudio")
                && let Some(ga) = gen_audio
            {
                extra_map.insert("generateAudio".to_string(), json!(ga));
            }
            if !extra_map.contains_key("watermark")
                && let Some(wm) = watermark
            {
                extra_map.insert("watermark".to_string(), json!(wm));
            }
        }
    }

    if !request.contains_key("providerOptions")
        && let Some(po) = input_obj
            .get("metadata")
            .and_then(|m| m.get("providerOptions"))
    {
        request.insert("providerOptions".to_string(), po.clone());
    }
    if !request.contains_key("images")
        && let Some(arr) = input_obj.get("referenceImages").and_then(Value::as_array)
    {
        request.insert("images".to_string(), normalize_reference_media_array(arr));
    }
    if !request.contains_key("videos")
        && let Some(arr) = input_obj.get("referenceVideos").and_then(Value::as_array)
    {
        request.insert("videos".to_string(), normalize_reference_media_array(arr));
    }
    if !request.contains_key("audios")
        && let Some(arr) = input_obj.get("referenceAudios").and_then(Value::as_array)
    {
        request.insert("audios".to_string(), normalize_reference_media_array(arr));
    }
}

fn build_env_from_ctx(ctx: &Value) -> Map<String, Value> {
    let mut env = Map::new();
    let mut request = Map::new();

    if let Some(obj) = ctx.as_object() {
        // 先合并嵌套 input，再允许顶层字段覆盖
        if let Some(input_obj) = obj.get("input").and_then(Value::as_object) {
            for (k, v) in input_obj {
                request.insert(k.clone(), v.clone());
            }
            project_frontend_config_into_request(&mut request, input_obj);
        }
        if let Some(req_obj) = obj.get("request").and_then(Value::as_object) {
            for (k, v) in req_obj {
                request.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in obj {
            if !matches!(k.as_str(), "input" | "request" | "response") {
                request.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        if let Some(resp) = obj.get("response") {
            env.insert("response".to_string(), resp.clone());
        }
        if let Some(tid) = obj
            .get("taskId")
            .or_else(|| obj.get("providerRequestId"))
            .cloned()
        {
            env.insert("taskId".to_string(), tid);
        }
    }

    // 兼容常见输入键名归一化：images / videos / audios 默认为空数组避免 $len 异常
    request
        .entry("images".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    request
        .entry("videos".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    request
        .entry("audios".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));

    env.insert("request".to_string(), Value::Object(request));
    env
}

fn build_operation_request(
    op: &V2OperationSpec,
    env: &Map<String, Value>,
) -> Result<PluginHttpRequest, PluginRuntimeError> {
    let method = if op.method.trim().is_empty() {
        "POST".to_string()
    } else {
        op.method.trim().to_ascii_uppercase()
    };

    let mut path = if let Some(ref tpl) = op.path_template {
        let evaluated = evaluate_expr(tpl, env)?;
        let s = value_to_string(&evaluated);
        if s.trim().is_empty() {
            op.path.clone()
        } else {
            s
        }
    } else {
        op.path.clone()
    };

    if let Some(task_id) = env.get("taskId").and_then(Value::as_str) {
        path = path.replace("{{taskId}}", task_id);
    }

    let mut headers = BTreeMap::new();
    let effective_content_type = if let Some(ref tpl) = op.content_type_template {
        let evaluated = evaluate_expr(tpl, env)?;
        let s = value_to_string(&evaluated);
        if s.trim().is_empty() {
            op.content_type.trim().to_string()
        } else {
            s.trim().to_string()
        }
    } else {
        op.content_type.trim().to_string()
    };
    let multipart = effective_content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data");
    if !effective_content_type.is_empty() && !multipart {
        headers.insert("Content-Type".to_string(), effective_content_type);
    }
    if let Some(ref hmap) = op.headers {
        for (k, v) in hmap {
            let evaluated = evaluate_expr(v, env)?;
            if !is_empty_val(&evaluated) {
                headers.insert(k.clone(), value_to_string(&evaluated));
            }
        }
    }

    if let Some(ref qmap) = op.query {
        let mut pairs = Vec::new();
        for (k, v) in qmap {
            let evaluated = evaluate_expr(v, env)?;
            if !is_empty_val(&evaluated) {
                pairs.push(format!(
                    "{}={}",
                    urlencoding_component(k),
                    urlencoding_component(&value_to_string(&evaluated))
                ));
            }
        }
        if !pairs.is_empty() {
            let sep = if path.contains('?') { '&' } else { '?' };
            path.push(sep);
            path.push_str(&pairs.join("&"));
        }
    }

    let mut body = if let Some(ref b) = op.body {
        let evaluated = evaluate_expr(b, env)?;
        if evaluated.is_null() {
            None
        } else {
            Some(evaluated)
        }
    } else {
        None
    };

    if let Some(ref fmap) = op.fields {
        let mut evaluated_fields = Map::new();
        for (k, v) in fmap {
            let ev = evaluate_expr(v, env)?;
            if !ev.is_null() {
                evaluated_fields.insert(k.clone(), ev);
            }
        }
        if !evaluated_fields.is_empty() {
            match body.as_mut() {
                Some(Value::Object(existing)) => {
                    for (k, v) in evaluated_fields {
                        existing.insert(k, v);
                    }
                }
                _ => body = Some(Value::Object(evaluated_fields)),
            }
        }
    }

    let mut files = Vec::new();
    if multipart {
        for file_spec in &op.files {
            if file_spec.name.trim().is_empty() {
                continue;
            }
            let evaluated = evaluate_expr(&file_spec.source, env)?;
            collect_file_parts(&file_spec.name, &file_spec.filename, &evaluated, &mut files);
        }
    }

    Ok(PluginHttpRequest {
        method,
        path,
        headers,
        body,
        multipart,
        files,
    })
}

fn collect_file_parts(
    field_name: &str,
    default_filename: &str,
    val: &Value,
    out: &mut Vec<PluginFilePart>,
) {
    match val {
        Value::Null => {}
        Value::Array(items) => {
            for item in items {
                collect_file_parts(field_name, default_filename, item, out);
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(PluginFilePart {
                    field_name: field_name.to_string(),
                    filename: default_file_name(default_filename),
                    source: trimmed.to_string(),
                    mime_type: String::new(),
                });
            }
        }
        Value::Object(map) => {
            let source = map
                .get("value")
                .or_else(|| map.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if source.is_empty() {
                return;
            }
            let filename = map
                .get("filename")
                .or_else(|| map.get("fileName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_filename);
            let mime_type = map
                .get("mimeType")
                .or_else(|| map.get("mime_type"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            out.push(PluginFilePart {
                field_name: field_name.to_string(),
                filename: default_file_name(filename),
                source,
                mime_type,
            });
        }
        _ => {}
    }
}

fn default_file_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "upload.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn apply_v2_variables(
    spec: &V2ProviderSpec,
    env: &mut Map<String, Value>,
) -> Result<(), PluginRuntimeError> {
    if spec.variables.is_empty() {
        return Ok(());
    }
    let mut vars = Map::new();
    for var in &spec.variables {
        if var.name.trim().is_empty() {
            continue;
        }
        env.insert("vars".to_string(), Value::Object(vars.clone()));
        let evaluated = evaluate_expr(&var.value, env)?;
        vars.insert(var.name.trim().to_string(), evaluated);
    }
    env.insert("vars".to_string(), Value::Object(vars));
    Ok(())
}

pub fn build_v2_submit_request(
    spec: &V2ProviderSpec,
    ctx: &Value,
) -> Result<PluginHttpRequest, PluginRuntimeError> {
    let op = spec.create.as_ref().ok_or_else(|| {
        PluginRuntimeError::InvalidOutput(format!("插件 {} 缺少 create 定义", spec.id))
    })?;
    let mut env = build_env_from_ctx(ctx);
    apply_v2_variables(spec, &mut env)?;
    for rule in &spec.validations {
        let passed = is_truthy(&evaluate_expr(&rule.assert, &env)?);
        if !passed {
            let msg = if rule.message.trim().is_empty() {
                "请求参数未通过插件校验".to_string()
            } else {
                rule.message.trim().to_string()
            };
            return Err(PluginRuntimeError::Validation(msg));
        }
    }
    build_operation_request(op, &env)
}

pub fn build_v2_poll_request(
    spec: &V2ProviderSpec,
    ctx: &Value,
) -> Result<PluginHttpRequest, PluginRuntimeError> {
    let op = spec.poll.as_ref().ok_or_else(|| {
        PluginRuntimeError::InvalidOutput(format!("插件 {} 不支持轮询 poll", spec.id))
    })?;
    let mut env = build_env_from_ctx(ctx);
    apply_v2_variables(spec, &mut env)?;
    build_operation_request(op, &env)
}

pub fn build_v2_result_request(
    spec: &V2ProviderSpec,
    ctx: &Value,
) -> Option<Result<PluginHttpRequest, PluginRuntimeError>> {
    let op = spec.result.as_ref()?;
    let mut env = build_env_from_ctx(ctx);
    if let Err(e) = apply_v2_variables(spec, &mut env) {
        return Some(Err(e));
    }
    Some(build_operation_request(op, &env))
}

pub(crate) fn build_v2_cancel_request(
    spec: &V2ProviderSpec,
    ctx: &Value,
) -> Result<Option<PluginHttpRequest>, PluginRuntimeError> {
    let Some(op) = &spec.cancel else { return Ok(None) };
    let mut env = build_env_from_ctx(ctx);
    apply_v2_variables(spec, &mut env)?;
    build_operation_request(op, &env).map(Some)
}

pub(crate) fn cancellation_status(
    spec: &V2ProviderSpec,
    resp: &Value,
) -> Result<String, PluginRuntimeError> {
    let Some(response) = &spec.response else {
        return Ok(String::new());
    };
    let mut env = Map::new();
    env.insert("response".to_string(), resp.clone());
    extract_string_field(response.status.as_ref(), &response.status_paths, resp, &env)
}

pub fn parse_v2_submit_response(
    spec: &V2ProviderSpec,
    resp: &Value,
) -> Result<PluginSubmitOutcome, PluginRuntimeError> {
    let resp_spec = spec.response.as_ref().cloned().unwrap_or_default();
    let mut env = Map::new();
    env.insert("response".to_string(), resp.clone());

    if let Some(err_msg) = detect_error_message(&resp_spec, resp, &env) {
        return Ok(PluginSubmitOutcome {
            provider_request_id: String::new(),
            status: "failed".to_string(),
            outputs: Vec::new(),
            error: Some(err_msg),
        });
    }

    let task_id = extract_string_field(resp_spec.task_id.as_ref(), &resp_spec.task_id_paths, resp, &env)?;
    let raw_status = extract_string_field(resp_spec.status.as_ref(), &resp_spec.status_paths, resp, &env)?;
    let message = extract_string_field(resp_spec.message.as_ref(), &resp_spec.message_paths, resp, &env)?;
    let outputs = extract_media_outputs(spec, &resp_spec, resp, &env)?;

    let normalized = normalize_status(&raw_status);
    let status = if !outputs.is_empty() && normalized != "failed" {
        "succeeded".to_string()
    } else if normalized == "failed" {
        "failed".to_string()
    } else if normalized == "succeeded" {
        "succeeded".to_string()
    } else if !task_id.is_empty() {
        "pending".to_string()
    } else {
        "failed".to_string()
    };

    let error = if status == "failed" {
        Some(if message.is_empty() {
            "上游未返回任务 ID 或生成结果".to_string()
        } else {
            message
        })
    } else {
        None
    };

    Ok(PluginSubmitOutcome {
        provider_request_id: task_id,
        status,
        outputs,
        error,
    })
}

pub fn parse_v2_poll_response(
    spec: &V2ProviderSpec,
    resp: &Value,
) -> Result<PluginPollOutcome, PluginRuntimeError> {
    let resp_spec = spec.response.as_ref().cloned().unwrap_or_default();
    let mut env = Map::new();
    env.insert("response".to_string(), resp.clone());

    if let Some(err_msg) = detect_error_message(&resp_spec, resp, &env) {
        return Ok(PluginPollOutcome {
            status: "failed".to_string(),
            progress: 0,
            stage: "failed".to_string(),
            outputs: Vec::new(),
            error: Some(err_msg),
        });
    }

    let raw_status = extract_string_field(resp_spec.status.as_ref(), &resp_spec.status_paths, resp, &env)?;
    let message = extract_string_field(resp_spec.message.as_ref(), &resp_spec.message_paths, resp, &env)?;
    let outputs = extract_media_outputs(spec, &resp_spec, resp, &env)?;
    let normalized = normalize_status(&raw_status);
    let progress = resp
        .get("progress")
        .or_else(|| resp.pointer("/data/progress"))
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0);

    if normalized == "succeeded" || (!outputs.is_empty() && normalized != "failed") {
        Ok(PluginPollOutcome {
            status: "succeeded".to_string(),
            progress: 100,
            stage: "completed".to_string(),
            outputs,
            error: None,
        })
    } else if normalized == "failed" {
        Ok(PluginPollOutcome {
            status: "failed".to_string(),
            progress,
            stage: "failed".to_string(),
            outputs: Vec::new(),
            error: Some(if message.is_empty() {
                "上游任务执行失败".to_string()
            } else {
                message
            }),
        })
    } else {
        Ok(PluginPollOutcome {
            status: "pending".to_string(),
            progress: progress.clamp(10, 95),
            stage: "polling".to_string(),
            outputs: Vec::new(),
            error: None,
        })
    }
}

fn normalize_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "succeeded" | "succeed" | "completed" | "complete" | "success" | "done" | "finished" => {
            "succeeded"
        }
        "failed" | "fail" | "error" | "cancelled" | "canceled" | "timeout" => "failed",
        _ => "pending",
    }
}

fn detect_error_message(
    spec: &V2ResponseSpec,
    resp: &Value,
    env: &Map<String, Value>,
) -> Option<String> {
    for path in &spec.error_paths {
        let val = lookup_path(resp, path);
        if is_empty_val(val) {
            continue;
        }
        // 数值 0 / "0" 默认视为成功码
        if is_zero_code(val) {
            continue;
        }
        if spec.success_codes.iter().any(|sc| vals_equal(sc, val)) {
            continue;
        }
        let msg = extract_string_field(spec.message.as_ref(), &spec.message_paths, resp, env)
            .unwrap_or_default();
        return Some(if msg.is_empty() {
            format!("上游错误 ({path}={})", value_to_string(val))
        } else {
            msg
        });
    }
    None
}

fn is_zero_code(val: &Value) -> bool {
    match val {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.trim() == "0" || s.trim().eq_ignore_ascii_case("ok"),
        Value::Bool(false) => true,
        _ => false,
    }
}

fn extract_string_field(
    expr: Option<&Value>,
    paths: &[String],
    resp: &Value,
    env: &Map<String, Value>,
) -> Result<String, PluginRuntimeError> {
    if let Some(e) = expr {
        let v = evaluate_expr(e, env)?;
        let s = value_to_string(&v);
        if !s.trim().is_empty() {
            return Ok(s);
        }
    }
    for p in paths {
        let v = lookup_path(resp, p);
        let s = value_to_string(v);
        if !s.trim().is_empty() {
            return Ok(s);
        }
    }
    Ok(String::new())
}

fn extract_media_outputs(
    provider: &V2ProviderSpec,
    spec: &V2ResponseSpec,
    resp: &Value,
    env: &Map<String, Value>,
) -> Result<Vec<MediaOutput>, PluginRuntimeError> {
    let mut outputs = Vec::new();
    let default_kind = if !spec.result_kind.trim().is_empty() {
        spec.result_kind.clone()
    } else {
        provider.primary_kind()
    };

    for (kind, expr_opt) in [
        ("video", spec.videos.as_ref()),
        ("image", spec.images.as_ref()),
        ("audio", spec.audios.as_ref()),
    ] {
        if let Some(expr) = expr_opt {
            let v = evaluate_expr(expr, env)?;
            collect_media_values(&v, kind, &mut outputs);
        }
    }

    if outputs.is_empty() {
        for path in &spec.result_url_paths {
            let v = lookup_path(resp, path);
            collect_media_values(v, &default_kind, &mut outputs);
        }
    }

    Ok(outputs)
}

fn collect_media_values(val: &Value, kind: &str, out: &mut Vec<MediaOutput>) {
    let mime = match kind {
        "video" => "video/mp4",
        "audio" => "audio/mpeg",
        _ => "image/png",
    };
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    out.push(MediaOutput {
                        kind: kind.to_string(),
                        url: trimmed.to_string(),
                        b64_json: String::new(),
                        mime_type: mime.to_string(),
                        width: 0,
                        height: 0,
                        duration_ms: 0,
                    });
                } else {
                    out.push(MediaOutput {
                        kind: kind.to_string(),
                        url: String::new(),
                        b64_json: trimmed.to_string(),
                        mime_type: mime.to_string(),
                        width: 0,
                        height: 0,
                        duration_ms: 0,
                    });
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_media_values(item, kind, out);
            }
        }
        Value::Object(map) => {
            let url = map
                .get("url")
                .or_else(|| map.get("video_url"))
                .or_else(|| map.get("image_url"))
                .or_else(|| map.get("audio_url"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            // 声明式图片协议将内联产物投影为 dataUrl，不能当作需要下载的 URL。
            let b64 = ["b64_json", "base64", "dataUrl"]
                .iter()
                .filter_map(|key| map.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .find(|v| !v.is_empty())
                .unwrap_or_default();
            let mime = b64.strip_prefix("data:")
                .and_then(|s| s.split_once(";base64,"))
                .map(|(ty, _)| ty)
                .filter(|ty| ty.split_once('/').is_some_and(|(family, sub)| {
                    family == kind && !sub.is_empty() && sub.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'-'|b'+'|b'.'))
                }))
                .unwrap_or(mime);
            if !url.is_empty() || !b64.is_empty() {
                out.push(MediaOutput {
                    kind: kind.to_string(),
                    url,
                    b64_json: b64.to_owned(),
                    mime_type: mime.to_string(),
                    width: map.get("width").and_then(Value::as_i64).unwrap_or(0),
                    height: map.get("height").and_then(Value::as_i64).unwrap_or(0),
                    duration_ms: map
                        .get("duration_ms")
                        .and_then(Value::as_i64)
                        .or_else(|| {
                            map.get("duration")
                                .and_then(|v| {
                                    v.as_f64()
                                        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                                })
                                .map(|sec| (sec * 1000.0).round() as i64)
                        })
                        .unwrap_or(0),
                });
            }
        }
        _ => {}
    }
}

// ---------- 声明式表达式求值器（对齐 backend/internal/protocol/expression.go） ----------

pub fn evaluate_expr(template: &Value, env: &Map<String, Value>) -> Result<Value, PluginRuntimeError> {
    match template {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(template.clone()),
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(inner) = trimmed.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
                Ok(env_path_value(env, inner.trim()))
            } else {
                Ok(Value::String(s.clone()))
            }
        }
        Value::Array(items) => {
            let mut res = Vec::with_capacity(items.len());
            for item in items {
                let v = evaluate_expr(item, env)?;
                if !v.is_null() {
                    res.push(v);
                }
            }
            Ok(Value::Array(res))
        }
        Value::Object(map) => {
            if map.len() == 1
                && let Some((op, operand)) = map.iter().next()
                && op.starts_with('$')
            {
                return evaluate_operator(op, operand, env);
            }
            let mut out = Map::new();
            for (k, v) in map {
                let evaluated = evaluate_expr(v, env)?;
                if !evaluated.is_null() {
                    out.insert(k.clone(), evaluated);
                }
            }
            Ok(Value::Object(out))
        }
    }
}

fn evaluate_operator(
    op: &str,
    operand: &Value,
    env: &Map<String, Value>,
) -> Result<Value, PluginRuntimeError> {
    match op {
        "$ref" => {
            let path = operand.as_str().unwrap_or("");
            Ok(env_path_value(env, path))
        }
        "$literal" => Ok(operand.clone()),
        "$coalesce" | "$default" => {
            let arr = operand.as_array().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput(format!("{op} requires an array"))
            })?;
            for item in arr {
                let val = evaluate_expr(item, env)?;
                if !is_empty_val(&val) {
                    return Ok(val);
                }
            }
            Ok(Value::Null)
        }
        "$concat" => {
            let arr = operand.as_array().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$concat requires an array".to_string())
            })?;
            let mut out = String::new();
            for item in arr {
                let val = evaluate_expr(item, env)?;
                if !val.is_null() {
                    out.push_str(&value_to_string(&val));
                }
            }
            Ok(Value::String(out))
        }
        "$concatArrays" => {
            let arr = operand.as_array().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$concatArrays requires an array".to_string())
            })?;
            let mut out = Vec::new();
            for item in arr {
                let val = evaluate_expr(item, env)?;
                if let Value::Array(xs) = val {
                    out.extend(xs);
                }
            }
            Ok(Value::Array(out))
        }
        "$map" | "$flatMap" | "$filter" => {
            let spec = operand.as_object().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput(format!("{op} requires an object"))
            })?;
            let from = evaluate_expr(spec.get("from").unwrap_or(&Value::Null), env)?;
            let alias = spec
                .get("as")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("item");
            let items = from.as_array().cloned().unwrap_or_default();
            let mut out = Vec::new();
            for (idx, item) in items.into_iter().enumerate() {
                let mut child = env.clone();
                child.insert(alias.to_string(), item.clone());
                child.insert(format!("{alias}Index"), json!(idx));
                if op == "$filter" {
                    let cond = evaluate_expr(spec.get("where").unwrap_or(&Value::Null), &child)?;
                    if is_truthy(&cond) {
                        out.push(item);
                    }
                } else {
                    let mapped = evaluate_expr(spec.get("in").unwrap_or(&Value::Null), &child)?;
                    if op == "$flatMap" {
                        if let Value::Array(xs) = mapped {
                            out.extend(xs);
                        }
                    } else if !mapped.is_null() {
                        out.push(mapped);
                    }
                }
            }
            Ok(Value::Array(out))
        }
        "$indexObject" => {
            let spec = operand.as_object().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$indexObject requires an object".to_string())
            })?;
            let from = evaluate_expr(spec.get("from").unwrap_or(&Value::Null), env)?;
            let alias = spec
                .get("as")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("item");
            let prefix = value_to_string(&evaluate_expr(
                spec.get("prefix").unwrap_or(&Value::Null),
                env,
            )?);
            let items = from.as_array().cloned().unwrap_or_default();
            let max_items = match spec.get("max") {
                Some(m) => {
                    let mv = value_to_i64(&evaluate_expr(m, env)?);
                    if mv >= 0 && (mv as usize) < items.len() {
                        mv as usize
                    } else {
                        items.len()
                    }
                }
                None => items.len(),
            };
            let mut out = Map::new();
            for (idx, item) in items.into_iter().take(max_items).enumerate() {
                let mut child = env.clone();
                child.insert(alias.to_string(), item);
                child.insert(format!("{alias}Index"), json!(idx));
                let val = evaluate_expr(spec.get("value").unwrap_or(&Value::Null), &child)?;
                if !is_empty_val(&val) {
                    out.insert(format!("{prefix}{idx}"), val);
                }
            }
            Ok(Value::Object(out))
        }
        "$first" => Ok(evaluate_expr(operand, env)?
            .as_array()
            .and_then(|a| a.first().cloned())
            .unwrap_or(Value::Null)),
        "$last" => Ok(evaluate_expr(operand, env)?
            .as_array()
            .and_then(|a| a.last().cloned())
            .unwrap_or(Value::Null)),
        "$at" => {
            let arr = operand.as_array().filter(|a| a.len() == 2).ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$at requires [array, index]".to_string())
            })?;
            let list = evaluate_expr(&arr[0], env)?;
            let idx = value_to_i64(&evaluate_expr(&arr[1], env)?);
            if idx < 0 {
                return Ok(Value::Null);
            }
            Ok(list
                .as_array()
                .and_then(|a| a.get(idx as usize).cloned())
                .unwrap_or(Value::Null))
        }
        "$len" => {
            let v = evaluate_expr(operand, env)?;
            let len = match v {
                Value::Array(a) => a.len(),
                Value::Object(m) => m.len(),
                Value::String(s) => s.chars().count(),
                _ => 0,
            };
            Ok(json!(len))
        }
        "$split" => {
            let arr = operand.as_array().filter(|a| a.len() == 2).ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$split requires [value, sep]".to_string())
            })?;
            let text = value_to_string(&evaluate_expr(&arr[0], env)?);
            let sep = value_to_string(&evaluate_expr(&arr[1], env)?);
            if sep.is_empty() {
                return Err(PluginRuntimeError::InvalidOutput(
                    "$split separator must not be empty".to_string(),
                ));
            }
            Ok(Value::Array(
                text.split(&sep).map(|s| Value::String(s.to_string())).collect(),
            ))
        }
        "$if" => {
            let spec = operand.as_object().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$if requires an object".to_string())
            })?;
            let cond = evaluate_expr(spec.get("condition").unwrap_or(&Value::Null), env)?;
            if is_truthy(&cond) {
                evaluate_expr(spec.get("then").unwrap_or(&Value::Null), env)
            } else {
                evaluate_expr(spec.get("else").unwrap_or(&Value::Null), env)
            }
        }
        "$switch" => {
            let spec = operand.as_object().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$switch requires an object".to_string())
            })?;
            if let Some(cases) = spec.get("cases").and_then(Value::as_array) {
                for c in cases {
                    if let Some(cm) = c.as_object() {
                        let when = evaluate_expr(cm.get("when").unwrap_or(&Value::Null), env)?;
                        if is_truthy(&when) {
                            return evaluate_expr(cm.get("then").unwrap_or(&Value::Null), env);
                        }
                    }
                }
            }
            evaluate_expr(spec.get("default").unwrap_or(&Value::Null), env)
        }
        "$omitEmpty" => {
            let val = evaluate_expr(operand, env)?;
            if is_empty_val(&val) {
                Ok(Value::Null)
            } else {
                Ok(val)
            }
        }
        "$lower" => Ok(Value::String(
            value_to_string(&evaluate_expr(operand, env)?).to_lowercase(),
        )),
        "$upper" => Ok(Value::String(
            value_to_string(&evaluate_expr(operand, env)?).to_uppercase(),
        )),
        "$trim" => Ok(Value::String(
            value_to_string(&evaluate_expr(operand, env)?).trim().to_string(),
        )),
        "$toString" => {
            let val = evaluate_expr(operand, env)?;
            if val.is_null() {
                Ok(Value::Null)
            } else {
                Ok(Value::String(value_to_string(&val)))
            }
        }
        "$toInt" => Ok(json!(value_to_i64(&evaluate_expr(operand, env)?))),
        "$toFloat" => Ok(value_to_f64_opt(&evaluate_expr(operand, env)?)
            .and_then(Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null)),
        "$toBool" => Ok(Value::Bool(is_truthy(&evaluate_expr(operand, env)?))),
        "$dataMime" => {
            let s = value_to_string(&evaluate_expr(operand, env)?);
            let mime = s
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(','))
                .map(|(meta, _)| meta.split(';').next().unwrap_or("").trim().to_string())
                .unwrap_or_default();
            Ok(Value::String(mime))
        }
        "$dataPayload" => {
            let s = value_to_string(&evaluate_expr(operand, env)?);
            let payload = s
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(','))
                .map(|(_, data)| data.to_string())
                .unwrap_or(s);
            Ok(Value::String(payload))
        }
        "$json" => {
            let val = evaluate_expr(operand, env)?;
            Ok(Value::String(val.to_string()))
        }
        "$merge" => {
            let arr = operand.as_array().ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$merge requires an array".to_string())
            })?;
            let mut out = Map::new();
            for item in arr {
                let val = evaluate_expr(item, env)?;
                if let Value::Object(m) = val {
                    for (k, v) in m {
                        out.insert(k, v);
                    }
                }
            }
            Ok(Value::Object(out))
        }
        "$sortByOrder" => {
            let val = evaluate_expr(operand, env)?;
            let mut items = val.as_array().cloned().unwrap_or_default();
            items.sort_by_key(|item| value_to_i64(lookup_path(item, "order")));
            Ok(Value::Array(items))
        }
        "$add" | "$multiply" | "$divide" | "$min" | "$max" => {
            let arr = operand.as_array().filter(|a| !a.is_empty()).ok_or_else(|| {
                PluginRuntimeError::InvalidOutput(format!("{op} requires non-empty array"))
            })?;
            if op == "$divide" {
                if arr.len() != 2 {
                    return Err(PluginRuntimeError::InvalidOutput(
                        "$divide requires [a, b]".to_string(),
                    ));
                }
                let a = value_to_f64(&evaluate_expr(&arr[0], env)?);
                let b = value_to_f64(&evaluate_expr(&arr[1], env)?);
                if b == 0.0 {
                    return Err(PluginRuntimeError::InvalidOutput(
                        "$divide denominator is zero".to_string(),
                    ));
                }
                return Ok(normalize_number(a / b));
            }
            let mut acc = match op {
                "$multiply" => 1.0,
                "$min" => f64::INFINITY,
                "$max" => f64::NEG_INFINITY,
                _ => 0.0,
            };
            for item in arr {
                let n = value_to_f64(&evaluate_expr(item, env)?);
                match op {
                    "$multiply" => acc *= n,
                    "$min" => acc = acc.min(n),
                    "$max" => acc = acc.max(n),
                    _ => acc += n,
                }
            }
            Ok(normalize_number(acc))
        }
        "$ceilStep" => {
            let arr = operand.as_array().filter(|a| a.len() == 2).ok_or_else(|| {
                PluginRuntimeError::InvalidOutput("$ceilStep requires [value, step]".to_string())
            })?;
            let v = value_to_f64(&evaluate_expr(&arr[0], env)?);
            let step = value_to_f64(&evaluate_expr(&arr[1], env)?);
            if step <= 0.0 {
                return Err(PluginRuntimeError::InvalidOutput(
                    "$ceilStep step must be positive".to_string(),
                ));
            }
            Ok(normalize_number((v / step).ceil() * step))
        }
        "$not" => Ok(Value::Bool(!is_truthy(&evaluate_expr(operand, env)?))),
        "$eq" | "$ne" | "$gt" | "$gte" | "$lt" | "$lte" | "$in" | "$and" | "$or" => {
            evaluate_comparison(op, operand, env)
        }
        other => Err(PluginRuntimeError::InvalidOutput(format!(
            "不支持的声明式算子: {other}"
        ))),
    }
}

fn evaluate_comparison(
    op: &str,
    operand: &Value,
    env: &Map<String, Value>,
) -> Result<Value, PluginRuntimeError> {
    let arr = operand.as_array().ok_or_else(|| {
        PluginRuntimeError::InvalidOutput(format!("{op} requires an array"))
    })?;
    match op {
        "$and" => {
            for item in arr {
                if !is_truthy(&evaluate_expr(item, env)?) {
                    return Ok(Value::Bool(false));
                }
            }
            Ok(Value::Bool(true))
        }
        "$or" => {
            for item in arr {
                if is_truthy(&evaluate_expr(item, env)?) {
                    return Ok(Value::Bool(true));
                }
            }
            Ok(Value::Bool(false))
        }
        _ => {
            if arr.len() != 2 {
                return Err(PluginRuntimeError::InvalidOutput(format!(
                    "{op} requires 2 operands"
                )));
            }
            let lhs = evaluate_expr(&arr[0], env)?;
            let rhs = evaluate_expr(&arr[1], env)?;
            let res = match op {
                "$eq" => vals_equal(&lhs, &rhs),
                "$ne" => !vals_equal(&lhs, &rhs),
                "$gt" => value_to_f64(&lhs) > value_to_f64(&rhs),
                "$gte" => value_to_f64(&lhs) >= value_to_f64(&rhs),
                "$lt" => value_to_f64(&lhs) < value_to_f64(&rhs),
                "$lte" => value_to_f64(&lhs) <= value_to_f64(&rhs),
                "$in" => rhs
                    .as_array()
                    .map(|xs| xs.iter().any(|x| vals_equal(&lhs, x)))
                    .unwrap_or(false),
                _ => false,
            };
            Ok(Value::Bool(res))
        }
    }
}

fn env_path_value(env: &Map<String, Value>, path: &str) -> Value {
    let root = Value::Object(env.clone());
    lookup_path(&root, path).clone()
}

fn lookup_path<'a>(root: &'a Value, path: &str) -> &'a Value {
    let mut cur = root;
    for part in path.trim().split('.') {
        if part.is_empty() {
            continue;
        }
        match cur {
            Value::Object(map) => match map.get(part) {
                Some(v) => cur = v,
                None => return &Value::Null,
            },
            Value::Array(arr) => {
                if let Ok(idx) = part.parse::<usize>()
                    && let Some(v) = arr.get(idx)
                {
                    cur = v;
                } else {
                    return &Value::Null;
                }
            }
            _ => return &Value::Null,
        }
    }
    cur
}

fn is_empty_val(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn value_to_i64(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

fn value_to_f64(v: &Value) -> f64 {
    value_to_f64_opt(v).unwrap_or(0.0)
}

fn value_to_f64_opt(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn vals_equal(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    if let (Some(fa), Some(fb)) = (value_to_f64_opt(a), value_to_f64_opt(b)) {
        return (fa - fb).abs() < f64::EPSILON;
    }
    if matches!((a, b), (Value::String(_), Value::String(_))) {
        return a.as_str() == b.as_str();
    }
    false
}

fn normalize_number(n: f64) -> Value {
    if n.is_finite() && (n - n.round()).abs() < 1e-9 {
        json!(n.round() as i64)
    } else {
        Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)
    }
}

fn urlencoding_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executes_real_kling_video_v2_manifest() {
        let raw = std::fs::read_to_string("../../../plugin-packages/kling-video/manifest.json")
            .expect("kling-video manifest should exist");
        let parsed = parse_v2_manifest_providers(&raw).unwrap();
        assert_eq!(parsed.len(), 1);
        let (_, _, spec) = &parsed[0];

        // 文生视频路径
        let t2v = build_v2_submit_request(
            spec,
            &json!({ "model": "kling-v2", "prompt": "雨夜霓虹", "duration": 5 }),
        )
        .unwrap();
        assert_eq!(t2v.method, "POST");
        assert_eq!(t2v.path, "/v1/videos/text2video");
        assert_eq!(t2v.body.as_ref().unwrap()["duration"], "5");

        // 图生视频路径自动切换
        let i2v = build_v2_submit_request(
            spec,
            &json!({
                "model": "kling-v2",
                "prompt": "人物回眸",
                "images": [{ "role": "first_frame", "value": "https://img.invalid/1.png", "order": 0 }]
            }),
        )
        .unwrap();
        assert_eq!(i2v.path, "/v1/videos/image2video");
        assert_eq!(i2v.body.as_ref().unwrap()["image"], "https://img.invalid/1.png");

        // 轮询路径
        let poll_req = build_v2_poll_request(
            spec,
            &json!({
                "providerRequestId": "kling-99",
                "images": [{ "role": "first_frame", "value": "https://img.invalid/1.png" }]
            }),
        )
        .unwrap();
        assert_eq!(poll_req.method, "GET");
        assert_eq!(poll_req.path, "/v1/videos/image2video/kling-99");

        // submit / poll 响应解析
        let sub = parse_v2_submit_response(
            spec,
            &json!({ "code": 0, "data": { "task_id": "kling-99", "task_status": "submitted" } }),
        )
        .unwrap();
        assert_eq!(sub.status, "pending");
        assert_eq!(sub.provider_request_id, "kling-99");

        let done = parse_v2_poll_response(
            spec,
            &json!({
                "code": 0,
                "data": {
                    "task_status": "succeed",
                    "task_result": { "videos": [{ "url": "https://cdn.invalid/out.mp4", "duration": "5.0" }] }
                }
            }),
        )
        .unwrap();
        assert_eq!(done.status, "succeeded");
        assert_eq!(done.outputs.len(), 1);
        assert_eq!(done.outputs[0].url, "https://cdn.invalid/out.mp4");
        assert_eq!(done.outputs[0].duration_ms, 5000);

        // jwt-hs256 缺失 secretKey 必须明确失败
        let mut h = BTreeMap::new();
        let mut q = Vec::new();
        assert!(apply_v2_auth(spec.auth.as_ref(), "ak", "", &mut h, &mut q).is_err());
        apply_v2_auth(spec.auth.as_ref(), "ak", "sk-secret", &mut h, &mut q).unwrap();
        let auth_hdr = h.get("Authorization").unwrap();
        assert!(auth_hdr.starts_with("Bearer "));
        assert_eq!(auth_hdr.split('.').count(), 3);
    }

    #[test]
    fn executes_real_newapi_video_references_v2_manifest() {
        let raw = std::fs::read_to_string(
            "../../../plugin-packages/newapi-video-references/manifest.json",
        )
        .expect("newapi-video-references manifest should exist");
        let parsed = parse_v2_manifest_providers(&raw).unwrap();
        let (_, _, spec) = &parsed[0];

        let req = build_v2_submit_request(
            spec,
            &json!({
                "model": "doubao-video",
                "prompt": "桌面上两个物件",
                "duration": 4,
                "aspectRatio": "16:9",
                "resolution": "720p",
                "generateAudio": false,
                "images": [
                    { "order": 1, "value": "https://img.invalid/second.png" },
                    { "order": 0, "value": "https://img.invalid/first.png" }
                ]
            }),
        )
        .unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/videos");
        let body = req.body.unwrap();
        assert_eq!(body["seconds"], "4");
        assert_eq!(body["images"][0], "https://img.invalid/first.png");
        assert_eq!(body["images"][1], "https://img.invalid/second.png");
        assert_eq!(body["metadata"]["ratio"], "16:9");

        let poll_req =
            build_v2_poll_request(spec, &json!({ "providerRequestId": "vid-123" })).unwrap();
        assert_eq!(poll_req.path, "/v1/videos/vid-123");

        let err_sub = parse_v2_submit_response(
            spec,
            &json!({ "error": { "code": "invalid_param", "message": "图片不可访问" } }),
        )
        .unwrap();
        assert_eq!(err_sub.status, "failed");
        assert_eq!(err_sub.error.as_deref(), Some("图片不可访问"));
    }

    #[test]
    fn executes_openai_videos_manifest_from_frontend_input_config() {
        let raw = std::fs::read_to_string(
            "../../../plugin-packages/openai-videos/manifest.json",
        )
        .expect("openai-videos manifest should exist");
        let parsed = parse_v2_manifest_providers(&raw).unwrap();
        let (_, _, spec) = &parsed[0];
        assert_eq!(spec.id, "newapi");

        let submit_req = build_v2_submit_request(
            spec,
            &json!({
                "kind": "video",
                "model": "seedance-2.0-gz",
                "prompt": "A static gray circle",
                "input": {
                    "mode": "video",
                    "config": {
                        "videoSeconds": "6",
                        "size": "16:9",
                        "vquality": "720",
                        "videoGenerateAudio": "false"
                    },
                    "referenceImages": [],
                    "referenceVideos": [],
                    "referenceAudios": []
                }
            }),
        )
        .unwrap();
        assert_eq!(submit_req.method, "POST");
        assert_eq!(submit_req.path, "/v1/videos");
        assert!(submit_req.multipart);
        let body = submit_req.body.unwrap();
        assert_eq!(body["model"], "seedance-2.0-gz");
        assert_eq!(body["seconds"], "6");
        assert_eq!(body["size"], "16:9");
        assert_eq!(body["aspect_ratio"], "16:9");
        assert_eq!(body["resolution_name"], "720");
        assert_eq!(body["generate_audio"], false);

        let poll_req = build_v2_poll_request(
            spec,
            &json!({ "providerRequestId": "vid-999", "taskId": "vid-999" }),
        )
        .unwrap();
        assert_eq!(poll_req.method, "GET");
        assert_eq!(poll_req.path, "/v1/videos/vid-999");

        let result_req = build_v2_result_request(
            spec,
            &json!({ "providerRequestId": "vid-999", "taskId": "vid-999" }),
        )
        .expect("openai-videos defines result endpoint")
        .unwrap();
        assert_eq!(result_req.method, "GET");
        assert_eq!(result_req.path, "/v1/videos/vid-999/content");
    }

    #[test]
    fn newapi_video_references_projects_frontend_reference_images_into_json_urls() {
        let raw = std::fs::read_to_string(
            "../../../plugin-packages/newapi-video-references/manifest.json",
        )
        .expect("newapi-video-references manifest should exist");
        let parsed = parse_v2_manifest_providers(&raw).unwrap();
        let (_, _, spec) = &parsed[0];
        assert_eq!(spec.id, "newapi-video-references");

        let submit_req = build_v2_submit_request(
            spec,
            &json!({
                "kind": "video",
                "model": "seedance-2.0-standard-multi",
                "prompt": "Animate both images",
                "input": {
                    "mode": "video",
                    "referenceImages": [
                        { "id": "img-1", "name": "a.png", "type": "image/png", "url": "https://example.org/a.png" },
                        { "id": "img-2", "name": "b.png", "type": "image/png", "url": "https://example.org/b.png" }
                    ],
                    "referenceVideos": [],
                    "referenceAudios": []
                }
            }),
        )
        .unwrap();
        let body = submit_req.body.unwrap();
        assert_eq!(
            body["images"],
            json!(["https://example.org/a.png", "https://example.org/b.png"])
        );
    }
}
