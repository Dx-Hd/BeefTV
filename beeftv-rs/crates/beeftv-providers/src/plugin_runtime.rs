//! 统一协议插件引擎与注册表：
//! - 内置/外部 JS 插件通过 `rquickjs` 沙箱执行（16MB 内存 / 1MB 栈 / 超时中断 / 函数名标识符校验）
//! - 原版 `plugin-packages/` 声明式 `beeftv.plugin/v2` 清单通过纯 Rust `plugin_v2` 引擎原生求值

use crate::plugin_v2::{
    build_v2_poll_request, build_v2_result_request, build_v2_submit_request,
    parse_v2_manifest_providers, parse_v2_poll_response, parse_v2_submit_response, V2AuthSpec,
    V2ProviderSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};
use thiserror::Error;

mod catalog;
mod reference;
pub use catalog::{PluginCatalog, PluginRegistry, PluginSkillPackage};
pub use reference::{MediaTransport, ReferenceContract};

const MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_STACK_BYTES: usize = 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 2000;

#[derive(Debug, Error)]
pub enum PluginRuntimeError {
    #[error("未找到协议插件: {0}")]
    NotFound(String),
    #[error("JS 插件沙箱未启用（请开启 js-sandbox feature）")]
    SandboxDisabled,
    #[error("JS 引擎初始化失败: {0}")]
    Init(String),
    #[error("JS 插件执行失败或超时: {0}")]
    Execution(String),
    #[error("插件输出或清单无效: {0}")]
    InvalidOutput(String),
    #[error("请求参数校验失败: {0}")]
    Validation(String),
    #[error("插件鉴权失败: {0}")]
    Auth(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolPluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default)]
    pub builtin: bool,
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_kind() -> String {
    "multi".to_string()
}

fn default_entry() -> String {
    "protocol.js".to_string()
}

#[derive(Debug, Clone)]
pub enum ProtocolEngine {
    QuickJs(String),
    DeclarativeV2(Box<V2ProviderSpec>),
}

#[derive(Debug, Clone)]
pub struct ProtocolPlugin {
    pub manifest: ProtocolPluginManifest,
    pub engine: ProtocolEngine,
    pub raw_manifest: Option<Value>,
}

impl ProtocolPlugin {
    pub fn auth_spec(&self) -> Option<&V2AuthSpec> {
        match &self.engine {
            ProtocolEngine::DeclarativeV2(spec) => spec.auth.as_ref(),
            ProtocolEngine::QuickJs(_) => None,
        }
    }

    pub fn expects_binary_payload(&self) -> bool {
        match &self.engine {
            ProtocolEngine::DeclarativeV2(spec) => spec
                .response
                .as_ref()
                .is_some_and(|r| r.binary_payload),
            ProtocolEngine::QuickJs(_) => false,
        }
    }

    pub fn build_submit_request(&self, ctx: &Value) -> Result<PluginHttpRequest, PluginRuntimeError> {
        match &self.engine {
            ProtocolEngine::QuickJs(script) => JsProtocolSandbox::build_submit_request(script, ctx),
            ProtocolEngine::DeclarativeV2(spec) => build_v2_submit_request(spec, ctx),
        }
    }

    pub fn parse_submit_response(
        &self,
        resp: &Value,
    ) -> Result<PluginSubmitOutcome, PluginRuntimeError> {
        match &self.engine {
            ProtocolEngine::QuickJs(script) => JsProtocolSandbox::parse_submit_response(script, resp),
            ProtocolEngine::DeclarativeV2(spec) => parse_v2_submit_response(spec, resp),
        }
    }

    pub fn build_poll_request(&self, ctx: &Value) -> Result<PluginHttpRequest, PluginRuntimeError> {
        match &self.engine {
            ProtocolEngine::QuickJs(script) => JsProtocolSandbox::build_poll_request(script, ctx),
            ProtocolEngine::DeclarativeV2(spec) => build_v2_poll_request(spec, ctx),
        }
    }

    pub fn build_result_request(
        &self,
        ctx: &Value,
    ) -> Option<Result<PluginHttpRequest, PluginRuntimeError>> {
        match &self.engine {
            ProtocolEngine::QuickJs(_) => None,
            ProtocolEngine::DeclarativeV2(spec) => build_v2_result_request(spec, ctx),
        }
    }

    pub fn parse_poll_response(&self, resp: &Value) -> Result<PluginPollOutcome, PluginRuntimeError> {
        match &self.engine {
            ProtocolEngine::QuickJs(script) => JsProtocolSandbox::parse_poll_response(script, resp),
            ProtocolEngine::DeclarativeV2(spec) => parse_v2_poll_response(spec, resp),
        }
    }

    pub fn invoke_function(&self, fn_name: &str, input: &Value) -> Result<Value, PluginRuntimeError> {
        match fn_name {
            "buildSubmitRequest" => serde_json::to_value(self.build_submit_request(input)?)
                .map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string())),
            "parseSubmitResponse" => serde_json::to_value(self.parse_submit_response(input)?)
                .map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string())),
            "buildPollRequest" => serde_json::to_value(self.build_poll_request(input)?)
                .map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string())),
            "parsePollResponse" => serde_json::to_value(self.parse_poll_response(input)?)
                .map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string())),
            other => Err(PluginRuntimeError::InvalidOutput(format!(
                "不支持的协议函数名: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginFilePart {
    pub field_name: String,
    #[serde(default)]
    pub filename: String,
    pub source: String,
    #[serde(default)]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginHttpRequest {
    #[serde(default = "default_post")]
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub multipart: bool,
    #[serde(default)]
    pub files: Vec<PluginFilePart>,
}

fn default_post() -> String {
    "POST".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaOutput {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub b64_json: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub width: i64,
    #[serde(default)]
    pub height: i64,
    #[serde(default)]
    pub duration_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginSubmitOutcome {
    #[serde(default)]
    pub provider_request_id: String,
    #[serde(default = "default_pending")]
    pub status: String,
    #[serde(default)]
    pub outputs: Vec<MediaOutput>,
    #[serde(default)]
    pub error: Option<String>,
}

fn default_pending() -> String {
    "pending".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginPollOutcome {
    #[serde(default = "default_pending")]
    pub status: String,
    #[serde(default)]
    pub progress: i64,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub outputs: Vec<MediaOutput>,
    #[serde(default)]
    pub error: Option<String>,
}

fn is_valid_js_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub struct JsProtocolSandbox;

impl JsProtocolSandbox {
    pub fn build_submit_request(
        script: &str,
        ctx_json: &Value,
    ) -> Result<PluginHttpRequest, PluginRuntimeError> {
        let val = Self::call_function(script, "buildSubmitRequest", ctx_json, DEFAULT_TIMEOUT_MS)?;
        serde_json::from_value(val).map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string()))
    }

    pub fn parse_submit_response(
        script: &str,
        resp_json: &Value,
    ) -> Result<PluginSubmitOutcome, PluginRuntimeError> {
        let val =
            Self::call_function(script, "parseSubmitResponse", resp_json, DEFAULT_TIMEOUT_MS)?;
        serde_json::from_value(val).map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string()))
    }

    pub fn build_poll_request(
        script: &str,
        ctx_json: &Value,
    ) -> Result<PluginHttpRequest, PluginRuntimeError> {
        let val = Self::call_function(script, "buildPollRequest", ctx_json, DEFAULT_TIMEOUT_MS)?;
        serde_json::from_value(val).map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string()))
    }

    pub fn parse_poll_response(
        script: &str,
        resp_json: &Value,
    ) -> Result<PluginPollOutcome, PluginRuntimeError> {
        let val = Self::call_function(script, "parsePollResponse", resp_json, DEFAULT_TIMEOUT_MS)?;
        serde_json::from_value(val).map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string()))
    }

    #[cfg(feature = "js-sandbox")]
    pub fn call_function(
        script: &str,
        fn_name: &str,
        input: &Value,
        timeout_ms: u64,
    ) -> Result<Value, PluginRuntimeError> {
        use rquickjs::{Context, Runtime};

        if !is_valid_js_identifier(fn_name) {
            return Err(PluginRuntimeError::InvalidOutput(format!(
                "非法的 JS 函数标识符: {fn_name}"
            )));
        }

        let rt = Runtime::new().map_err(|e| PluginRuntimeError::Init(e.to_string()))?;
        rt.set_memory_limit(MAX_MEMORY_BYTES);
        rt.set_max_stack_size(MAX_STACK_BYTES);

        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(50));
        rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));

        let ctx = Context::full(&rt).map_err(|e| PluginRuntimeError::Init(e.to_string()))?;

        let serialized_input = serde_json::to_string(input)
            .map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string()))?;
        let safe_json_literal = serde_json::to_string(&serialized_input)
            .map_err(|e| PluginRuntimeError::InvalidOutput(e.to_string()))?
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");

        let wrapper = format!(
            r#"(function() {{
                const module = {{ exports: {{}} }};
                const exports = module.exports;
                {script}
                const target = (typeof {fn_name} === 'function')
                    ? {fn_name}
                    : (module.exports && typeof module.exports.{fn_name} === 'function' ? module.exports.{fn_name} : null);
                if (!target) {{
                    throw new Error("missing exported function: {fn_name}");
                }}
                const input = JSON.parse({safe_json_literal});
                const result = target(input);
                return JSON.stringify(result === undefined ? null : result);
            }})()"#
        );

        let raw_output: String = ctx.with(|js| {
            js.eval::<String, _>(wrapper)
                .map_err(|e| PluginRuntimeError::Execution(e.to_string()))
        })?;

        serde_json::from_str(&raw_output)
            .map_err(|_| PluginRuntimeError::InvalidOutput("协议脚本返回了无效 JSON".into()))
    }

    #[cfg(not(feature = "js-sandbox"))]
    pub fn call_function(
        _script: &str,
        _fn_name: &str,
        _input: &Value,
        _timeout_ms: u64,
    ) -> Result<Value, PluginRuntimeError> {
        Err(PluginRuntimeError::SandboxDisabled)
    }
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl PluginRegistry {
    pub fn with_builtins() -> Self {
        let registry = Self::empty();
        registry.register(ProtocolPlugin {
            manifest: ProtocolPluginManifest {
                id: "openai-images".to_string(),
                name: "OpenAI 兼容图片生成协议".to_string(),
                version: "1.0.0".to_string(),
                kind: "image".to_string(),
                entry: "builtin".to_string(),
                builtin: true,
            },
            engine: ProtocolEngine::QuickJs(BUILTIN_OPENAI_IMAGES_JS.to_string()),
            raw_manifest: None,
        });
        registry.register(ProtocolPlugin {
            manifest: ProtocolPluginManifest {
                id: "async-video-generic".to_string(),
                name: "通用异步视频生成与轮询协议".to_string(),
                version: "1.0.0".to_string(),
                kind: "video".to_string(),
                entry: "builtin".to_string(),
                builtin: true,
            },
            engine: ProtocolEngine::QuickJs(BUILTIN_ASYNC_VIDEO_JS.to_string()),
            raw_manifest: None,
        });
        registry
    }

    pub fn load_from_dir(&self, dir: impl AsRef<Path>) -> usize {
        if self.bundled_dir().is_some() {
            // 启动后只能由插件中心校验并替换整份快照。
            return 0;
        }
        let Ok(entries) = std::fs::read_dir(dir.as_ref()) else {
            return 0;
        };
        let mut loaded = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || path.is_symlink() {
                continue;
            }
            let manifest_path = path.join("manifest.json");
            if manifest_path.is_symlink()
                || !manifest_path
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() <= 512 << 10)
            {
                continue;
            }
            let Ok(manifest_raw) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };

            let Ok(raw) = serde_json::from_str::<Value>(&manifest_raw) else {
                continue;
            };
            if raw["enabled"] == false {
                continue;
            }
            if raw["apiVersion"].is_null()
                && let Ok(mut manifest) =
                    serde_json::from_str::<ProtocolPluginManifest>(&manifest_raw)
            {
                let script_path = path.join(&manifest.entry);
                if manifest.entry.ends_with(".js")
                    && !manifest.entry.contains([':', '\\'])
                    && !Path::new(&manifest.entry).is_absolute()
                    && !Path::new(&manifest.entry)
                        .components()
                        .any(|part| matches!(part, std::path::Component::ParentDir))
                    && !script_path.is_symlink()
                    && script_path
                        .metadata()
                        .is_ok_and(|meta| meta.is_file() && meta.len() <= 2 << 20)
                    && let (Ok(target), Ok(root)) =
                        (script_path.canonicalize(), path.canonicalize())
                    && target.starts_with(root)
                    && let Ok(script) = std::fs::read_to_string(target)
                {
                    manifest.builtin = false;
                    self.register(ProtocolPlugin {
                        manifest,
                        engine: ProtocolEngine::QuickJs(script),
                        raw_manifest: serde_json::from_str(&manifest_raw).ok(),
                    });
                    loaded += 1;
                    continue;
                }
            }

            if let Ok(providers) = parse_v2_manifest_providers(&manifest_raw) {
                let parsed_raw = Some(raw);
                for (name, version, spec) in providers {
                    if spec.create.is_none() {
                        continue;
                    }
                    let kind = spec.primary_kind();
                    let id = spec.id.clone();
                    self.register(ProtocolPlugin {
                        manifest: ProtocolPluginManifest {
                            id,
                            name,
                            version,
                            kind,
                            entry: "declarative-v2".to_string(),
                            builtin: false,
                        },
                        engine: ProtocolEngine::DeclarativeV2(Box::new(spec)),
                        raw_manifest: parsed_raw.clone(),
                    });
                    loaded += 1;
                }
            }
        }
        loaded
    }
}

const BUILTIN_OPENAI_IMAGES_JS: &str = r#"
function buildSubmitRequest(ctx) {
    const input = ctx.input || {};
    const config = input.config || {};
    const size = input.size || config.size || "1024x1024";
    const quality = String(input.quality || config.quality || "").trim().toLowerCase();
    const body = {
        model: ctx.model,
        prompt: ctx.prompt || "",
        n: Number(input.imageCount || input.n || config.count || 1),
        response_format: input.responseFormat || "b64_json"
    };
    if (size !== "auto") body.size = size;
    if (quality && quality !== "auto") {
        body.quality = ({ "1k":"low", "2k":"medium", "4k":"high" })[quality] || quality;
    }
    if (input.extra && [true,"true"].includes(input.extra.transparentBackground)) {
        body.background = "transparent";
    }
    const images = input.referenceImages || input.images || [];
    const files = images.map((ref,index) => {
        const source = typeof ref === "string" ? ref : ref.url || ref.value;
        if (!source || !/^(data:image\/|https?:\/\/)/i.test(source)) throw Error("未解析到参考图片");
        const mask = ref.role === "mask";
        return {
            fieldName: mask ? "mask" : "image",
            filename: mask ? "mask.png" : "image-" + index + ".png",
            source,
            mimeType: ref.mimeType || ref.type || ""
        };
    });
    return {
        method: "POST",
        path: files.length ? "/images/edits" : "/images/generations",
        headers: {},
        multipart: files.length > 0,
        files,
        body
    };
}

function parseSubmitResponse(resp) {
    const data = Array.isArray(resp.data) ? resp.data : [];
    const outputs = data.map(item => ({
        kind: "image",
        url: item.url || "",
        b64Json: item.b64_json || "",
        mimeType: "image/png",
        width: 0,
        height: 0,
        durationMs: 0
    }));
    if (outputs.length === 0) {
        return {
            providerRequestId: resp.id || "",
            status: "failed",
            outputs: [],
            error: (resp.error && resp.error.message) || "上游未返回图片结果"
        };
    }
    return {
        providerRequestId: resp.id || "",
        status: "succeeded",
        outputs: outputs,
        error: null
    };
}
"#;

const BUILTIN_ASYNC_VIDEO_JS: &str = r#"
function buildSubmitRequest(ctx) {
    const input = ctx.input || {};
    return {
        method: "POST",
        path: "/videos/generations",
        headers: {},
        body: {
            model: ctx.model || "seedance-1-pro",
            prompt: ctx.prompt || "",
            duration: input.duration || 5,
            aspect_ratio: input.aspectRatio || "16:9",
            image_url: input.imageUrl || undefined
        }
    };
}

function parseSubmitResponse(resp) {
    const taskId = resp.id || resp.task_id || (resp.data && (resp.data.id || resp.data.task_id)) || "";
    const rawStatus = String(resp.status || (resp.data && resp.data.status) || "pending").toLowerCase();
    const directUrl = resp.video_url || (resp.data && resp.data.video_url) || "";
    if (directUrl) {
        return {
            providerRequestId: String(taskId),
            status: "succeeded",
            outputs: [{
                kind: "video",
                url: String(directUrl),
                b64Json: "",
                mimeType: "video/mp4",
                width: 0,
                height: 0,
                durationMs: 0
            }],
            error: null
        };
    }
    if (!taskId) {
        return {
            providerRequestId: "",
            status: "failed",
            outputs: [],
            error: (resp.error && resp.error.message) || "上游未返回异步任务 ID"
        };
    }
    return {
        providerRequestId: String(taskId),
        status: rawStatus === "failed" ? "failed" : "pending",
        outputs: [],
        error: null
    };
}

function buildPollRequest(ctx) {
    return {
        method: "GET",
        path: "/videos/generations/" + encodeURIComponent(ctx.providerRequestId || ""),
        headers: {},
        body: null
    };
}

function parsePollResponse(resp) {
    const rawStatus = String(resp.status || (resp.data && resp.data.status) || "pending").toLowerCase();
    const progress = Number(resp.progress || (resp.data && resp.data.progress) || 0);
    if (rawStatus === "succeeded" || rawStatus === "completed" || rawStatus === "success") {
        const videoUrl = resp.video_url
            || (resp.output && resp.output.video_url)
            || (resp.data && resp.data.video_url)
            || "";
        return {
            status: "succeeded",
            progress: 100,
            stage: "completed",
            outputs: videoUrl ? [{
                kind: "video",
                url: String(videoUrl),
                b64Json: "",
                mimeType: "video/mp4",
                width: 0,
                height: 0,
                durationMs: 0
            }] : [],
            error: null
        };
    }
    if (rawStatus === "failed" || rawStatus === "error" || rawStatus === "cancelled") {
        return {
            status: "failed",
            progress: progress,
            stage: "failed",
            outputs: [],
            error: String((resp.error && resp.error.message) || resp.error || "视频生成失败")
        };
    }
    return {
        status: "pending",
        progress: Math.max(10, Math.min(95, progress || 30)),
        stage: "polling",
        outputs: [],
        error: null
    };
}
"#;

#[cfg(all(test, feature = "js-sandbox"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quickjs_runs_builtin_image_and_video_protocol_plugins() {
        let registry = PluginRegistry::with_builtins();
        let img_plugin = registry.get("openai-images").unwrap();
        let req = img_plugin
            .build_submit_request(
                &json!({ "model": "gpt-image-1", "prompt": "霓虹雨夜街景", "input": { "size": "1024x1024" } }),
            )
            .unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/images/generations");

        let edit=img_plugin.build_submit_request(&json!({"model":"fixture","prompt":"编辑", "input":{
            "config":{"quality":"2k","size":"1024x1536","count":1},
            "referenceImages":[{"url":"data:image/png;base64,YQ=="},{"role":"mask","value":"data:image/png;base64,Yg=="}]
        }})).unwrap();
        assert!(edit.multipart);
        assert_eq!(edit.path,"/images/edits");
        assert_eq!(edit.files[0].field_name,"image");
        assert_eq!(edit.files[1].field_name,"mask");
        let body=edit.body.unwrap();
        assert_eq!(body["size"],"1024x1536");
        assert_eq!(body["quality"],"medium");

        let parsed = img_plugin
            .parse_submit_response(&json!({ "data": [{ "url": "https://cdn.example.invalid/a.png" }] }))
            .unwrap();
        assert_eq!(parsed.status, "succeeded");
        assert_eq!(parsed.outputs.len(), 1);
    }

    #[test]
    fn quickjs_rejects_invalid_fn_name_and_interrupts_infinite_loop() {
        assert!(
            JsProtocolSandbox::call_function("", "foo(); bar", &json!({}), 120).is_err(),
            "non-identifier fn_name must be rejected"
        );
        let bad_script = r#"
            function buildSubmitRequest(ctx) {
                while (true) {}
            }
        "#;
        assert!(
            JsProtocolSandbox::call_function(bad_script, "buildSubmitRequest", &json!({}), 120)
                .is_err()
        );
    }
}
