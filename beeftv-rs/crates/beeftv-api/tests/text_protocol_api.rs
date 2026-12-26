//! 使用真实 API、任务队列和本机 HTTP 上游，覆盖网页提交到回放的完整路径。

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, Uri},
    routing::post,
};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{Database, DbConfig, repo};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::PluginRegistry;
use beeftv_tasks::{
    text_replay::TextReplayHub,
    worker::{TaskWorkerHandle, spawn_task_worker},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

struct Capture {
    path: String,
    headers: HeaderMap,
    body: Value,
}
struct Fixture {
    db: Database,
    app: Router,
    worker: TaskWorkerHandle,
    base: String,
    server: tokio::task::JoinHandle<()>,
    reply: Arc<Mutex<(StatusCode, String)>>,
    requests: Arc<Mutex<Vec<Capture>>>,
}
impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("beeftv-text-{}", Uuid::new_v4()));
        let db = Database::open(&DbConfig::from_data_dir(&dir)).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let owner = repo::ensure_default_workspace(db.pool()).await.unwrap().id;
        let storage = LocalResourceStore::from_data_dir(&dir);
        let text_replay = TextReplayHub::new();
        let plugin_registry = PluginRegistry::with_builtins();
        let worker = spawn_task_worker(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            1,
        );
        let agent =
            AgentRuntime::new(WorkspaceOps::new(db.clone(), owner.clone(), Some(worker.clone())));
        let app = build_router(AppState {
            db: db.clone(),
            workspace_id: owner,
            storage,
            text_replay,
            plugin_registry,
            agent,
            worker: worker.clone(),
            security: SecurityConfig::default(),
            rate_limiter: RateLimiter::new(),
        });
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reply = Arc::new(Mutex::new((StatusCode::OK, String::new())));
        let queue = requests.clone();
        let outgoing = reply.clone();
        let upstream = Router::new().fallback(post(
            move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
                let (status, data) = outgoing.lock().unwrap().clone();
                queue.lock().unwrap().push(Capture {
                    path: uri.to_string(),
                    headers,
                    body,
                });
                let mime = if data.starts_with('{') {
                    "application/json"
                } else {
                    "text/event-stream; charset=utf-8"
                };
                let body = if mime.starts_with("text/event-stream") {
                    let chunks = data
                        .as_bytes()
                        .chunks(2)
                        .map(|chunk| Ok::<_, std::io::Error>(chunk.to_vec()))
                        .collect::<Vec<_>>();
                    Body::from_stream(futures::stream::iter(chunks))
                } else {
                    Body::from(data)
                };
                async move {
                    (
                        status,
                        [("content-type", mime), ("location", "/redirected")],
                        body,
                    )
                }
            },
        ));
        let server = tokio::spawn(async move { axum::serve(socket, upstream).await.unwrap() });
        Self {
            db,
            app,
            worker,
            server,
            requests,
            reply,
            base,
        }
    }
    async fn api(&self, method: Method, path: &str, data: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api{path}"))
            .header("content-type", "application/json")
            .body(Body::from(data.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    fn input(&self, protocol: &str, stream: bool) -> Value {
        json!({"mode":"text","prompt":"新问题","textOptions":{"stream":stream,"thinking":true},
            "textHistory":[{"role":"user","content":"历史"},{"role":"assistant","content":"回复"}],
            "maxOutputTokens":123,"temperature":0.3,
            "config":{"baseUrl":self.base,"interfaceType":protocol,"model":"test-name","systemPrompt":"按要求回答",
                "headers":{"x-marker":"custom","authorization":"should-not-override","x-api-key":"wrong","x-goog-api-key":"wrong"},
                "apiKey":"fixture-only"}})
    }
    async fn run(&self, input: Value, status: StatusCode, reply: String) -> Value {
        *self.reply.lock().unwrap() = (status, reply);
        let (status, created) = self
            .api(
                Method::POST,
                "/tasks",
                json!({"type":"canvas_text","model":"test-name",
            "prompt":"新问题","operation":"text","input":input}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let id = created["data"]["id"].as_str().unwrap();
        for _ in 0..240 {
            let (_, response) = self.api(Method::GET, &format!("/tasks/{id}"), Value::Null).await;
            let task = &response["data"];
            if task["status"] == "succeeded" || task["status"] == "failed" {
                assert!(!task.to_string().contains("fixture-only"));
                return task.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("task {id} did not terminate");
    }
    fn take(&self) -> Capture {
        let mut requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "不得自动改用其他协议重发");
        requests.pop().unwrap()
    }
    async fn finish(self) {
        self.worker.shutdown();
        self.server.abort();
        self.db.pool().close().await;
        std::fs::remove_dir_all(self.db.data_dir()).unwrap();
    }
}

fn output(task: &Value) -> Value {
    assert_eq!(task["status"], "succeeded", "{task}");
    assert_eq!(task["outcome"]["phase"], "ready");
    let result = task["resultJson"].as_str().unwrap();
    assert!(!result.contains("hidden"), "{result}");
    serde_json::from_str(result).unwrap()
}

#[tokio::test]
async fn web_text_config_reaches_the_selected_wire_protocol_and_extracts_visible_output() {
    let f = Fixture::new().await;
    for (protocol, path, payload) in [
        (
            "chat-completion",
            "/v1/chat/completions",
            json!({"choices":[{"message":{"content":"正文","reasoning_content":"hidden"}}]}),
        ),
        (
            "openai-response",
            "/v1/responses",
            json!({"output":[{"type":"reasoning","text":"hidden"},{"type":"message","content":[{"type":"output_text","text":"正文"}]}]}),
        ),
        (
            "claude-api",
            "/v1/messages",
            json!({"type":"message","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"正文"}]}),
        ),
        (
            "gemini-generate-content",
            "/v1beta/models/test-name:generateContent",
            json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"hidden"},{"text":"正文"}]}}]}),
        ),
    ] {
        let mut input = f.input(protocol, false);
        input["referenceImages"] = json!([{"url":"data:image/png;base64,YQ=="}]);
        if protocol == "claude-api" {
            input["config"]["interfaceType"] = json!("");
            input["config"]["apiFormat"] = json!("claude");
        }
        if protocol == "openai-response" {
            input["textOptions"]["stream"] = json!(true);
            input["config"]["capabilityConfig"] = json!({"version":1,"text":{"streaming":false}});
        }
        let task = f.run(input, StatusCode::OK, payload.to_string()).await;
        assert_eq!(output(&task)["text"], "正文");
        let req = f.take();
        assert_eq!(req.path, path);
        assert_eq!(req.headers["x-marker"], "custom");
        let b = &req.body;
        for key in ["thinking", "reasoning", "reasoning_effort"] {
            assert!(b.get(key).is_none());
        }
        if protocol == "gemini-generate-content" {
            assert!(!req.headers.contains_key("authorization"));
            assert_eq!(req.headers["x-goog-api-key"], "fixture-only");
            assert_eq!(b["systemInstruction"]["parts"][0]["text"], "按要求回答");
            assert_eq!(b["contents"][1]["role"], "model");
            assert_eq!(b["contents"][2]["parts"][0]["text"], "新问题");
            assert_eq!(b["contents"][2]["parts"][1]["inlineData"]["data"], "YQ==");
            assert_eq!(b["generationConfig"]["maxOutputTokens"], 123);
            continue;
        }
        assert_eq!(b["stream"], false);
        assert_eq!(b["model"], "test-name");
        if protocol == "claude-api" {
            assert!(!req.headers.contains_key("authorization"));
            assert_eq!(req.headers["x-api-key"], "fixture-only");
            assert_eq!(req.headers["anthropic-version"], "2023-06-01");
            assert_eq!(b["system"], "按要求回答");
            assert_eq!(b["messages"][2]["content"][1]["source"]["type"], "base64");
            assert_eq!(b["max_tokens"], 123);
        } else {
            assert_eq!(req.headers["authorization"], "Bearer fixture-only");
            assert!(!req.headers.contains_key("x-api-key"));
            let (messages, limit, kind) = if protocol == "openai-response" {
                ("input", "max_output_tokens", "input_image")
            } else {
                ("messages", "max_tokens", "image_url")
            };
            assert_eq!(b[limit], 123);
            assert_eq!(b[messages][0]["content"], "按要求回答");
            assert_eq!(b[messages][1]["content"], "历史");
            assert_eq!(b[messages][3]["content"][0]["text"], "新问题");
            assert_eq!(b[messages][3]["content"][1]["type"], kind);
        }
    }
    f.finish().await;
}

#[tokio::test]
async fn all_protocols_stream_only_visible_text_and_replay_without_duplicate_summary() {
    let f = Fixture::new().await;
    for (protocol, frames) in [
        (
            "openai-chat-completions",
            vec![
                json!({"choices":[{"delta":{"content":"上","reasoning_content":"hidden"}}]}),
                json!({"choices":[{"delta":{"content":"下"},"finish_reason":"stop"}]}),
            ],
        ),
        (
            "responses",
            vec![
                json!({"type":"response.reasoning_summary_text.delta","delta":"hidden"}),
                json!({"type":"response.output_text.delta","delta":"上"}),
                json!({"type":"response.output_text.delta","delta":"下"}),
                json!({"type":"response.completed","response":{"output_text":"上下"}}),
            ],
        ),
        (
            "anthropic-messages",
            vec![
                json!({"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hidden"}}),
                json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"上"}}),
                json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"下"}}),
                json!({"type":"message_stop"}),
            ],
        ),
        (
            "google-gemini-generate-content",
            vec![
                json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"hidden"},{"text":"上"}]}}]}),
                json!({"candidates":[{"content":{"parts":[{"text":"下"}]},"finishReason":"STOP"}]}),
            ],
        ),
    ] {
        let stream = frames.iter().map(|v| format!("data: {v}\r\n\r\n")).collect();
        let task = f.run(f.input(protocol, true), StatusCode::OK, stream).await;
        assert_eq!(output(&task)["text"], "上下");
        let req = f.take();
        if protocol == "google-gemini-generate-content" {
            assert_eq!(req.path, "/v1beta/models/test-name:streamGenerateContent?alt=sse");
        } else {
            assert_eq!(req.body["stream"], true)
        }
        let (_, page) = f
            .api(
                Method::GET,
                &format!("/tasks/{}/text-deltas?after=0", task["id"].as_str().unwrap()),
                Value::Null,
            )
            .await;
        let deltas = page["data"]["deltas"].as_array().unwrap();
        assert_eq!(deltas.len(), 2, "{page}");
        assert_eq!(deltas[0]["content"], "上");
        assert_eq!(deltas[1]["content"], "下");
        assert!(page["data"]["complete"] == true && !page.to_string().contains("hidden"));
    }
    f.finish().await;
}

#[tokio::test]
async fn tool_only_output_is_pending_data_and_never_executed() {
    let f = Fixture::new().await;
    let mut input = f.input("openai-response", false);
    input["agentRequests"] = json!({"canonical":{"messages":[{"role":"user","content":"请选一个工具"}],
        "tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}}],"toolChoice":"required"}});
    let payload = json!({"output":[{"type":"function_call","name":"lookup","call_id":"id-7","arguments":"{\"a\":1}"}]});
    let task = f.run(input, StatusCode::OK, payload.to_string()).await;
    let result = output(&task);
    let capture = f.take();
    assert_eq!(capture.body["tools"][0]["name"], "lookup");
    assert_eq!(capture.body["tool_choice"], "required");
    assert_eq!(result["toolCalls"][0]["id"], "id-7");
    assert_eq!(result["toolCalls"][0]["function"]["arguments"], "{\"a\":1}");
    f.finish().await;
}

#[tokio::test]
async fn invalid_protocol_and_transport_failures_never_fallback_or_persist_raw_error() {
    let f = Fixture::new().await;
    let mut bad = f.input("responses", false);
    bad["config"]["capabilityConfig"] = json!({"text":{"streaming":"yes"}});
    for input in [bad, f.input("not-installed", true)] {
        let task = f.run(input, StatusCode::OK, "{}".into()).await;
        assert_eq!(task["errorCode"], "CONFIG_INVALID", "{task}");
        assert!(f.requests.lock().unwrap().is_empty());
    }
    for (status, data) in [
        (StatusCode::UNAUTHORIZED, r#"{"error":"hidden"}"#),
        (
            StatusCode::OK,
            r#"{"error":{"message":"hidden"},"output_text":"invalid"}"#,
        ),
        (
            StatusCode::OK,
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"未完成\"}\n\n",
        ),
        (
            StatusCode::OK,
            "event: response.failed\ndata: {\"message\":\"hidden\"}\n\n",
        ),
    ] {
        let task = f.run(f.input("responses", true), status, data.into()).await;
        assert_eq!(task["status"], "failed", "{task}");
        assert!(!task.to_string().contains("hidden"));
        assert_eq!(f.take().path, "/v1/responses");
    }
    f.finish().await;
}

#[tokio::test]
async fn fixed_origin_text_rejects_redirect_and_ignores_callers_headers() {
    use beeftv_providers::{
        client::{ProviderClientError, SafeHttpClient},
        text_protocol::TextRequest,
    };
    let f = Fixture::new().await;
    *f.reply.lock().unwrap() = (StatusCode::TEMPORARY_REDIRECT, "{}".into());
    let request = TextRequest::prepare(
        "chat-completion",
        &f.base,
        "sample",
        "local-test",
        &[
            ("authorization".into(), "replacement".into()),
            ("x-plugin".into(), "override".into()),
        ],
        true,
        "test",
        &json!({}),
    )
    .unwrap();
    let result = request
        .send(&SafeHttpClient::from_env().unwrap(), |_| async { Ok(()) })
        .await;
    assert!(matches!(result, Err(ProviderClientError::InvalidRedirect)));
    let capture = f.take();
    assert_eq!(capture.path, "/v1/chat/completions");
    assert_eq!(capture.headers["authorization"], "Bearer local-test");
    assert!(!capture.headers.contains_key("x-plugin"));
    f.finish().await;
}

#[tokio::test]
async fn workspace_capability_drafts_are_normalized_and_invalid_settings_fail() {
    let f = Fixture::new().await;
    let path = "/workspace/model-config/capability";
    let (status, raw) = f
        .api(
            Method::POST,
            path,
            json!({"protocol":"openai-response","capability":"text",
        "capabilityConfig":{"text":{"streaming":false,"references":{"maxImages":4}}}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    let data = &raw["data"];
    assert_eq!(data["version"], 1);
    assert_eq!(data["capabilityConfig"]["text"], data["text"]);
    assert_eq!(data["text"]["thinking"], true);
    assert_eq!(data["text"]["streaming"], false);
    assert_eq!(data["text"]["references"]["maxImages"], 4);
    assert_eq!(data["text"]["references"]["promptMaxChars"], 32000);
    assert_eq!(data["image"]["maxOutputs"], 15);
    assert_eq!(data["image"]["outputFormat"]["supported"], true);
    assert_eq!(data["video"]["duration"]["default"], 6);
    let (status, raw) = f
        .api(
            Method::POST,
            path,
            json!({"protocol":"gemini-image","capabilityConfig":{
        "image":{"quality":{"supported":false},"responseFormat":{"value":" URL "}}}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw["data"]["image"]["size"]["parameter"], "aspect_ratio");
    assert_eq!(raw["data"]["image"]["quality"]["values"], json!([]));
    assert_eq!(raw["data"]["image"]["responseFormat"]["value"], "url");
    let (status, raw) = f
        .api(Method::POST, path, json!({"protocol":"newapi-channel-1"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw["data"]["video"]["references"]["maxVideos"], 3);
    assert_eq!(raw["data"]["video"]["generateAudio"]["default"], true);
    for invalid in [
        json!({"capability":"other"}),
        json!({"capability":true}),
        json!({"capabilityConfig":{"image":{"size":{"parameter":"size","default":""}}}}),
        json!({"videoCapabilitiesVersion":"v4"}),
        json!({"capabilityConfig":{"version":2}}),
        json!({"capabilityConfig":{"text":{"references":{"maxImages":101}}}}),
        json!({"capabilityConfig":{"image":{"fixedOutputs":17}}}),
        json!({"capabilityConfig":{"video":{"references":{"minImages":10}}}}),
        json!({"capabilityConfig":{"video":{"duration":{"selection":"enum","values":[3,3],"default":3}}}}),
        json!({"capabilityConfig":{"video":{"duration":{"max":3601}}}}),
        json!({"capabilityConfig":{"video":{"operationReferences":{"unsupported":{"maxImages":1}}}}}),
    ] {
        let (status, reply) = f.api(Method::POST, path, invalid.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid} {reply}");
        assert_ne!(reply["code"], 0);
    }
    f.finish().await;
}
