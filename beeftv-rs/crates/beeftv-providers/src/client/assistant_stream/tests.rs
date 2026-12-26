use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TEST_KEY: &str = "assistant-channel-fixture";

fn catalog() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{"name":"describe_canvas","parameters":{"type":"object"}}}),
    ]
}
fn call(id: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":"describe_canvas","arguments":args}})
}
fn event(part: Value) -> String {
    format!(
        "data: {}\r\n\r\n",
        json!({"choices":[{"index":0,"delta":part}]})
    )
}

#[tokio::test]
async fn split_utf8_and_two_interleaved_functions_reach_one_completion() {
    let tools = catalog();
    let mut deltas = vec![];
    let mut reader = Reader::new(false, &tools, TEST_KEY, |chunk| {
        deltas.push(chunk);
        async { Ok(()) }
    });
    let wire = format!(
        ": ping\r\n\r\n{}{}{}{}data: [DONE]\n\n",
        event(json!({"content":"天台assistant-chan","tool_calls":[
            {"index":1,"id":"call_b","type":"function","function":{"name":"describe_canvas","arguments":"{\"index\":"}},
            {"index":0,"id":"call_a","type":"function","function":{"name":"describe_canvas","arguments":"{\"title\":\"雨"}}
        ]})),
        event(
            json!({"content":"nel-fixture","tool_calls":[{"index":0,"function":{"arguments":"夜\"}"}}]})
        ),
        event(json!({"content":"镜头","tool_calls":[{"index":1,"function":{"arguments":"12}"}}]})),
        event(json!({}))
    );
    for byte in wire.as_bytes().chunks(1) {
        if reader.push(byte).await.unwrap() {
            break;
        }
    }
    let result = reader.finish().await.unwrap();
    assert_eq!(result.content, "天台[已隐藏]镜头");
    assert_eq!(deltas.concat(), result.content);
    assert_eq!(result.tool_calls.len(), 2);
    assert_eq!(result.tool_calls[0].id, "call_a");
    assert_eq!(result.tool_calls[0].arguments, json!({"title":"雨夜"}));
    assert_eq!(result.tool_calls[1].arguments, json!({"index":12}));
}

async fn decoded(raw: &str, sse: bool) -> Result<ChatCompletionResponse, Error> {
    let tools = catalog();
    let mut reader = Reader::new(sse, &tools, TEST_KEY, |_| async { Ok(()) });
    reader.push(raw.as_bytes()).await?;
    reader.finish().await
}

#[tokio::test]
async fn invalid_or_unfinished_calls_never_become_empty_objects() {
    let valid = call("r1", json!("{}"));
    let live = event(json!({"tool_calls":[valid.clone()]}));
    assert!(decoded(&live, true).await.is_err(), "EOF 不代表完成");
    assert!(decoded(&format!("{live}data: [DONE]"), true).await.is_ok());
    let partial = event(json!({"tool_calls":[call("r1",json!("{\"x\":"))]}));
    assert!(
        decoded(&format!("{partial}data: [DONE]\n\n"), true)
            .await
            .is_err()
    );
    let mut forged = valid.clone();
    forged["function"]["name"] = json!("undeclared");
    for calls in [
        vec![forged],
        vec![valid.clone(), valid],
        vec![call("", json!({}))],
        vec![call("id", json!("not JSON"))],
        vec![call("id", json!("[1]"))],
        vec![call("id", json!("{\"x\":{\"k\":\"a\",\"k\":\"b\"}}"))],
        vec![call("id", json!({"__proto__":{}}))],
        vec![call("id", json!({"text":TEST_KEY}))],
        vec![call("id", json!({"prompt":"q".repeat(ARGUMENT_LIMIT)}))],
    ] {
        let response =
            json!({"choices":[{"message":{"content":null,"tool_calls":calls}}]}).to_string();
        let err = decoded(&response, false).await.unwrap_err();
        assert!(!err.to_string().contains(TEST_KEY));
    }
    let truncated = json!({"choices":[{"finish_reason":"length","message":{"tool_calls":[call("id",json!({}))]}}]});
    assert!(decoded(&truncated.to_string(), false).await.is_err());
    assert!(decoded("data: [DONE]\n\n", true).await.is_err());
    assert!(
        decoded("data: {\"choices\":[],\"error\":\"key\"}\n\n", true)
            .await
            .is_err()
    );
    assert!(matches!(
        decoded(&"X".repeat(MESSAGE_LIMIT + 1), true).await,
        Err(Error::PayloadTooLarge)
    ));
}

#[tokio::test]
async fn multiline_event_and_missing_blank_line_keep_the_original_body() {
    let wire = concat!(
        "data: {\"choices\": [\n",
        "data: {\"delta\":{\"content\":\"前\"}}\n",
        "data: ]}\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"后\"}}]}\n",
        "data: [DONE]\n"
    );
    assert_eq!(decoded(wire, true).await.unwrap().content, "前后");
}

#[tokio::test]
async fn stream_can_be_cancelled_without_executing_later_calls() {
    let tools = catalog();
    let mut reader = Reader::new(true, &tools, "", |_| async { Err(Error::Cancelled) });
    let result = reader
        .push(
            format!(
                "{}{}data: [DONE]\n\n",
                event(json!({"content":"取消"})),
                event(json!({"tool_calls":[call("r1",json!({}))]}))
            )
            .as_bytes(),
        )
        .await;
    assert!(matches!(result, Err(Error::Cancelled)));
}

async fn fixture(status: u16, response: String) -> (String, tokio::task::JoinHandle<Value>) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut stream, _) = socket.accept().await.unwrap();
        let mut bytes = vec![];
        let mut buf = [0u8; 4096];
        let end = loop {
            let count = stream.read(&mut buf).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&buf[..count]);
            if let Some(index) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let head = std::str::from_utf8(&bytes[..end])
            .unwrap()
            .to_ascii_lowercase();
        assert!(head.starts_with("post /v1/chat/completions "));
        assert!(head.contains(&format!("authorization: bearer {TEST_KEY}")));
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap()
            .parse::<usize>()
            .unwrap();
        while bytes.len() < end + length {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0);
            bytes.extend_from_slice(&buf[..n]);
        }
        let raw = format!(
            "HTTP/1.1 {status} Result\r\nLocation: http://localhost/ignored\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        stream.write_all(raw.as_bytes()).await.unwrap();
        serde_json::from_slice(&bytes[end..end + length]).unwrap()
    });
    (base, task)
}

#[tokio::test]
async fn ordinary_json_tools_and_error_redaction_use_the_same_request() {
    let tools = catalog();
    let messages = [json!({"role":"user","content":"请看参考"})];
    let raw = json!({"choices":[{"message":{"content":[{"type":"text","text":"回复"}],"tool_calls":[call("id",json!({"key":"value"}))]}}]});
    let client = SafeHttpClient::from_env().unwrap();
    let mut deltas = vec![];
    let (base, server) = fixture(200, raw.to_string()).await;
    let reply = stream_assistant(
        &client,
        &base,
        TEST_KEY,
        "local",
        &messages,
        &tools,
        |delta| {
            deltas.push(delta);
            async { Ok(()) }
        },
    )
    .await
    .unwrap();
    let wire = server.await.unwrap();
    assert_eq!(wire["stream"], true);
    assert_eq!(wire["tools"], json!(tools));
    assert_eq!(wire["tool_choice"], "auto");
    assert_eq!(deltas, ["回复"]);
    assert_eq!(reply.tool_calls[0].arguments, json!({"key":"value"}));
    let (base, server) = fixture(200, raw.to_string()).await;
    let ordinary = super::super::chat_completions_with_tools(
        &client, &base, TEST_KEY, "local", &messages, &tools, None,
    )
    .await
    .unwrap();
    assert_eq!(ordinary.content, reply.content);
    assert_eq!(server.await.unwrap()["stream"], false);
    for status in [401, 307] {
        let (base, server) = fixture(status, format!("sensitive {TEST_KEY}")).await;
        let error = stream_assistant(
            &client,
            &base,
            TEST_KEY,
            "local",
            &messages,
            &tools,
            |_| async { Ok(()) },
        )
        .await
        .unwrap_err();
        assert!(!error.to_string().contains(TEST_KEY));
        if status == 307 {
            assert!(matches!(error, Error::InvalidRedirect))
        }
        server.await.unwrap();
    }
}
