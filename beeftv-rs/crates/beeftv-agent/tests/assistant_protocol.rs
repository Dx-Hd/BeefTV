use axum::{
    Json, Router,
    extract::OriginalUri,
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::post,
};
use beeftv_agent::attachments::privacy::Policy;
use beeftv_core::model_config;
use beeftv_providers::client::{AssistantInputError, SafeHttpClient, check_assistant_inputs};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const ACTIVE: &str = "local-active-placeholder";
const PRIVATE: &str = "secondary-private-fixture";
const IMAGE: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jfWQAAAAASUVORK5CYII=";
type Request = (String, HeaderMap, Value);

fn events(frames: Vec<Value>) -> Response {
    let body = frames
        .into_iter()
        .map(|v| {
            format!(
                "event: {}\r\ndata: {v}\r\n\r\n",
                v["type"].as_str().unwrap()
            )
        })
        .collect::<String>();
    ([("content-type", "text/event-stream")], body).into_response()
}

fn claude(model: &str) -> Response {
    if model == "follow" {
        return Json(json!({"type":"message","stop_reason":"end_turn","content":[{"type":"text","text":"已完成"}]})).into_response();
    }
    let args = if model == "broken" { "1" } else { "1}" };
    events(vec![
        json!({"type":"message_start","message":{"role":"assistant"}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"读图，secondary-"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"private-fixture。"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call_1","name":"lookup","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"shot\":"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":args}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ])
}

fn responses(model: &str) -> Response {
    if model == "follow" {
        return Json(json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"已完成"}]}]})).into_response();
    }
    let args = if model == "broken" {
        r#"{"shot":1,"shot":2}"#
    } else {
        r#"{"shot":1}"#
    };
    let call = json!({"type":"function_call","id":"fn_1","call_id":"call_1","name":"lookup","arguments":args});
    events(vec![
        json!({"type":"response.created"}),
        json!({"type":"response.output_text.delta","delta":"读图，secondary-"}),
        json!({"type":"response.output_text.delta","delta":"private-fixture。"}),
        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fn_1","call_id":"call_1","name":"lookup","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fn_1","delta":&args[..5]}),
        json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fn_1","delta":&args[5..]}),
        json!({"type":"response.function_call_arguments.done","output_index":1,"item_id":"fn_1","arguments":args}),
        json!({"type":"response.output_item.done","output_index":1,"item":call}),
        json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"message","content":[{"type":"output_text","text":"读图，secondary-private-fixture。"}]},call]}}),
    ])
}

async fn serve() -> (String, mpsc::Receiver<Request>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel(8);
    let api = Router::new().fallback(post(
        move |OriginalUri(uri): OriginalUri, h: HeaderMap, Json(v): Json<Value>| async move {
            let model = v["model"].as_str().unwrap().to_owned();
            tx.send((uri.path().to_owned(), h, v)).await.unwrap();
            match uri.path() {
                "/v1/messages" => claude(&model),
                "/v1/responses" => responses(&model),
                _ => panic!("出现额外协议请求"),
            }
        },
    ));
    let handle = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    (base, rx, handle)
}

async fn exercise(protocol: &str) {
    let dir = std::env::temp_dir().join(format!("assistant-protocol-{}", uuid::Uuid::new_v4()));
    let revision = model_config::load(&dir).unwrap().revision;
    model_config::save(
        &dir,
        json!({"channels":[{"id":"primary","apiKey":ACTIVE},{"id":"other","apiKey":PRIVATE}]}),
        revision,
    )
    .unwrap();
    let policy = Policy::load(&dir).unwrap();
    let client = SafeHttpClient::from_env().unwrap();
    let (base, mut requests, server) = serve().await;
    let mut messages = vec![
        json!({"role":"system","content":"只读画面"}),
        json!({"role":"user","content":[
        {"type":"text","text":"读取第一镜"},{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{IMAGE}")}}]}),
    ];
    let tools = [
        json!({"type":"function","function":{"name":"lookup","description":"查询","parameters":{"type":"object","properties":{"shot":{"type":"integer"}}}}}),
    ];
    let mut deltas = Vec::new();
    let result = policy
        .stream_protocol(
            protocol,
            &client,
            &base,
            ACTIVE,
            "first",
            &messages,
            &tools,
            |v| {
                deltas.push(v);
                async { Ok(()) }
            },
        )
        .await
        .unwrap();
    assert_eq!(result.content, "读图，[已隐藏]。");
    assert_eq!(result.content, deltas.concat());
    assert_eq!(result.tool_calls.len(), 1);
    let call = &result.tool_calls[0];
    assert_eq!(call.id, "call_1");
    assert_eq!(call.name, "lookup");
    assert_eq!(call.arguments, json!({"shot":1}));
    let (path, h, first) = requests.recv().await.unwrap();
    let anthropic = protocol == "claude-api";
    assert_eq!(first["stream"], true);
    if anthropic {
        assert_eq!(path, "/v1/messages");
        assert_eq!(h["x-api-key"], ACTIVE);
        assert!(!h.contains_key("authorization"));
        assert!(h.contains_key("anthropic-version"));
        assert_eq!(first["system"], "只读画面");
        assert_eq!(
            first["messages"][0]["content"][1]["source"],
            json!({"type":"base64","media_type":"image/png","data":IMAGE})
        );
        assert_eq!(first["tools"][0]["input_schema"]["type"], "object");
    } else {
        assert_eq!(path, "/v1/responses");
        assert_eq!(h["authorization"], format!("Bearer {ACTIVE}"));
        assert!(!h.contains_key("x-api-key"));
        assert_eq!(first["input"][0]["content"], "只读画面");
        assert_eq!(
            first["input"][1]["content"][1],
            json!({"type":"input_image","image_url":format!("data:image/png;base64,{IMAGE}")})
        );
        assert_eq!(first["tools"][0]["parameters"]["type"], "object");
    }
    assert_eq!(first["tools"][0]["name"], "lookup");
    messages.push(json!({"role":"assistant","content":result.content,"tool_calls":[{"id":call.id,"type":"function",
       "function":{"name":call.name,"arguments":call.arguments.to_string()}}]}));
    messages.push(json!({"role":"tool","tool_call_id":call.id,"content":"已找到第一镜"}));
    let mut observed = String::new();
    let second = policy
        .stream_protocol(
            protocol,
            &client,
            &base,
            ACTIVE,
            "follow",
            &messages,
            &tools,
            |v| {
                observed.push_str(&v);
                async { Ok(()) }
            },
        )
        .await
        .unwrap();
    assert!(second.tool_calls.is_empty());
    assert_eq!(second.content, "已完成");
    assert_eq!(observed, second.content);
    let (again, _, body) = requests.recv().await.unwrap();
    assert_eq!(again, path);
    assert!(!body.to_string().contains(PRIVATE));
    if anthropic {
        assert_eq!(
            body["messages"][1]["content"][1],
            json!({"type":"tool_use","name":"lookup","id":"call_1","input":{"shot":1}})
        );
        assert_eq!(
            body["messages"][2]["content"][0],
            json!({"type":"tool_result","tool_use_id":"call_1","content":"已找到第一镜"})
        );
    } else {
        assert_eq!(
            body["input"][3],
            json!({"type":"function_call","name":"lookup","call_id":"call_1","arguments":"{\"shot\":1}"})
        );
        assert_eq!(
            body["input"][4],
            json!({"type":"function_call_output","call_id":"call_1","output":"已找到第一镜"})
        );
    }
    assert!(
        policy
            .stream_protocol(
                protocol,
                &client,
                &base,
                ACTIVE,
                "broken",
                &messages,
                &tools,
                |_| async { Ok(()) }
            )
            .await
            .is_err()
    );
    assert_eq!(requests.recv().await.unwrap().0, path);
    let audio = [
        json!({"role":"user","content":[{"type":"input_audio","input_audio":{"format":"wav","data":"YQ=="}}]}),
    ];
    assert_eq!(
        check_assistant_inputs(protocol, &audio),
        Err(AssistantInputError::UnsupportedAudio)
    );
    assert!(
        policy
            .stream_protocol(
                protocol,
                &client,
                &base,
                ACTIVE,
                "no_charge",
                &audio,
                &tools,
                |_| async { Ok(()) }
            )
            .await
            .is_err()
    );
    let video = [
        json!({"role":"user","content":[{"type":"video_url","video_url":{"url":"data:video/mp4;base64,YQ=="}}]}),
    ];
    if anthropic {
        assert_eq!(
            check_assistant_inputs(protocol, &video),
            Err(AssistantInputError::UnsupportedVideo)
        );
        assert!(
            policy
                .stream_protocol(
                    protocol,
                    &client,
                    &base,
                    ACTIVE,
                    "no_charge",
                    &video,
                    &tools,
                    |_| async { Ok(()) }
                )
                .await
                .is_err()
        );
    }
    assert!(requests.try_recv().is_err());
    server.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn claude_streams_media_tools_and_scoped_results() {
    exercise("claude-api").await
}

#[tokio::test]
async fn responses_aliases_stream_media_tools_and_scoped_results() {
    exercise("openai-response").await;
    assert!(check_assistant_inputs("responses", &[]).is_ok());
    assert_eq!(
        check_assistant_inputs("unknown", &[]),
        Err(AssistantInputError::UnsupportedProtocol)
    );
}
