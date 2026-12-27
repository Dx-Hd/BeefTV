use super::*;
use crate::{
    client::{
        ChatMessage, PartialDownload, SafeHttpClient, TextGenerationRequest,
        stream_openai_chat_completions,
    },
    outbound::OutboundPolicy,
};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde_json::json;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
    time::timeout,
};

pub(crate) fn recorder() -> (Recorder, mpsc::UnboundedReceiver<Call>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(move |call| {
            let tx = tx.clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                let _ = tx.send(call);
            })
        }),
        rx,
    )
}

fn client() -> SafeHttpClient {
    SafeHttpClient::new(OutboundPolicy {
        allow_private_upstreams: true,
        allowed_private_hosts: vec![],
    })
    .unwrap()
}

async fn fixture(responses: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for reply in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 || head.len() > 65536 {
                    return;
                }
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|s| s == b"\r\n\r\n") {
                    break;
                }
            }
            stream.write_all(reply.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    format!("http://{addr}")
}

fn reply(headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{headers}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn chat(base_url: String) -> TextGenerationRequest {
    TextGenerationRequest {
        base_url,
        api_key: "test-only-fixture-key".into(),
        model: "privateModel".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "privateBody".into(),
        }],
        temperature: None,
    }
}

#[tokio::test]
async fn stream_reports_usage_once_and_never_retains_text_or_api_credentials() {
    let stream = concat!(
        "data: {\"id\":\"reply-1\",\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"last\"}}],\"usage\":{\"completion_tokens\":1}}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"prompt_tokens_details\":{\"cached_tokens\":0}}}\n\n",
        "data: [DONE]\n\n"
    );
    let url = fixture(vec![reply(
        "Content-Type: text/event-stream\r\nX-Request-Id: trace-stream-4",
        stream,
    )])
    .await;
    let (sink, mut calls) = recorder();
    let mut deltas = Vec::new();
    let text = observe(
        sink,
        stream_openai_chat_completions(&client(), &chat(format!("{url}/never-save")), |s| {
            deltas.push(s);
            async { Ok(()) }
        }),
    )
    .await
    .unwrap();
    assert_eq!(text, "firstlast");
    assert_eq!(deltas, ["first", "last"]);
    let call = calls.try_recv().unwrap();
    assert!(calls.try_recv().is_err());
    assert!(chrono::DateTime::parse_from_rfc3339(&call.started_at).is_ok());
    assert!(call.duration_ms >= 0);
    assert_eq!(
        (
            call.status_code,
            call.input_tokens,
            call.output_tokens,
            call.cached_tokens
        ),
        (200, Some(10), Some(2), Some(0))
    );
    assert_eq!(call.response_id, "trace-stream-4");
    assert_eq!(call.request_kind, "create");
    assert_eq!(call.path, "/v1/chat/completions");
    assert_eq!(call.api_format, "openai");
    assert!(call.error_code.is_empty());
    let record = format!("{call:?}");
    for raw in [
        "fixture-key",
        "privateModel",
        "privateBody",
        "never-save",
        "first",
        "last",
        "127.0.0.1",
    ] {
        assert!(!record.contains(raw));
    }
}

#[tokio::test]
async fn one_event_per_redirect_and_safely_filtered_metadata_on_200_failure() {
    let body = r#"{"success":false,"error":{"code":"policy_blocked","message":"never-display"},"requestId":"reflected42"}"#;
    let url=fixture(vec![
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: /job-user-name?signature=bound12345\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into(),
        reply("Content-Type: application/json\r\nX-Request-Id: job-reflected42\r\nRequest-Id: bound12345",body),
    ]).await;
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer reflected42"),
    );
    let client = client();
    let (sink, mut calls) = recorder();
    let loaded = observe(
        sink,
        capture(Kind::Poll, async {
            let response = client
                .send_json(
                    Method::POST,
                    &format!("{url}/redirect?key=fixture-only"),
                    headers,
                    None,
                )
                .await?;
            let doc = response.json::<Value>().await?;
            metadata(&doc);
            Ok::<_, ProviderClientError>(doc)
        }),
    )
    .await
    .unwrap();
    assert_eq!(loaded["error"]["message"], "never-display");
    let redirect = calls.try_recv().unwrap();
    let call = calls.try_recv().unwrap();
    assert!(calls.try_recv().is_err());
    assert_eq!(redirect.status_code, 307);
    assert_eq!(call.status_code, 200);
    assert_eq!(call.method, "POST");
    assert_eq!(call.request_kind, "poll");
    assert_eq!(call.path, "/http/poll");
    assert_eq!(call.error_code, "policy_blocked");
    assert!(call.response_id.is_empty());
    let output = format!("{redirect:?}{call:?}");
    for raw in [
        "fixture-only",
        "reflected42",
        "bound12345",
        "job-user-name",
        "never-display",
        "127.0.0.1",
    ] {
        assert!(!output.contains(raw));
    }
}

#[tokio::test]
async fn stream_dropped_after_headers_records_once_without_waiting_for_more_input() {
    let url = fixture(vec![reply(
        "Content-Type: text/event-stream\r\nX-Request-Id: stream-5",
        "data: {\"choices\":[{\"delta\":{\"content\":\"some\"}}]}\n\n",
    )])
    .await;
    let (sink, mut calls) = recorder();
    let reached = Arc::new(tokio::sync::Notify::new());
    let signal = reached.clone();
    let task = tokio::spawn(observe(sink, async move {
        stream_openai_chat_completions(&client(), &chat(url), move |_| {
            signal.notify_one();
            std::future::pending()
        })
        .await
    }));
    timeout(Duration::from_secs(5), reached.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let call = timeout(Duration::from_secs(5), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.response_id, "stream-5");
    assert_eq!(call.status_code, 200);
    assert_eq!(call.error_code, "request_cancelled");
    assert!(calls.recv().await.is_none());
}

#[tokio::test]
async fn multipart_and_signed_object_transfers_do_not_consume_responses() {
    let url = fixture(vec![
        reply("Content-Type: application/json", "first"),
        reply("Content-Type: application/json", "second"),
        reply("Content-Type: image/png", "third"),
    ])
    .await;
    let (sink, mut calls) = recorder();
    observe(sink, async {
        let c = client();
        let target = Url::parse(&format!("{url}/credential-with-path?sig=signedValue")).unwrap();
        let form = reqwest::multipart::Form::new().text("upload", "hiddenField");
        let form_response = c
            .send_multipart(
                Method::POST,
                &format!("{url}/v1/images/edits"),
                HeaderMap::new(),
                form,
            )
            .await
            .unwrap();
        assert_eq!(form_response.text().await.unwrap(), "first");
        let response = c
            .put_object(&target, HeaderMap::new(), reqwest::Body::from("input"))
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "second");
        let (bytes, mime) = c.download_bytes_limited(target.as_str(), 16).await.unwrap();
        assert_eq!(bytes, b"third");
        assert_eq!(mime.as_deref(), Some("image/png"));
    })
    .await;
    for (kind, path) in [
        ("create", "/v1/images/edits"),
        ("upload", "/http/upload"),
        ("download", "/http/download"),
    ] {
        let call = calls.try_recv().unwrap();
        assert_eq!(call.path, path);
        assert_eq!(call.request_kind, kind);
        assert_eq!(call.status_code, 200);
        assert!(call.input_tokens.is_none());
        assert!(call.error_code.is_empty());
    }
    assert!(calls.try_recv().is_err());
}

#[tokio::test]
async fn ranged_download_failure_and_resume_keep_separate_status() {
    let url=fixture(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: 8\r\nETag: \"strong\"\r\nConnection: close\r\n\r\npart".into(),
        reply("Content-Type: image/jpeg\r\nContent-Range: bytes 4-7/8\r\nETag: \"strong\"","two!").replacen("200 OK","206 Partial Content",1)
    ]).await;
    let (sink, mut calls) = recorder();
    let (body, _) = observe(
        sink,
        client().download_image(
            &format!("{url}/opaque?sig=fixture"),
            &HeaderMap::new(),
            &mut PartialDownload::default(),
            32,
        ),
    )
    .await
    .unwrap();
    assert_eq!(body, b"parttwo!");
    let first = calls.try_recv().unwrap();
    let resumed = calls.try_recv().unwrap();
    assert_eq!(first.status_code, 200);
    assert_eq!(first.request_kind, "download");
    assert_eq!(first.error_code, "response_failed");
    assert_eq!(resumed.status_code, 206);
    assert_eq!(resumed.request_kind, "download");
    assert!(resumed.error_code.is_empty());
    assert!(calls.try_recv().is_err());
}

#[tokio::test]
async fn nested_and_concurrent_operations_are_isolated_including_transport_failures() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let missing = format!(
        "http://{}/non-public?sig=not-for-log",
        listener.local_addr().unwrap()
    );
    let (a, mut one) = recorder();
    let (b, mut two) = recorder();
    let (c, mut three) = recorder();
    let url = fixture(vec![reply("X-Request-Id: rolled-id", "ignored")]).await;
    drop(listener);
    let http = client();
    let private_off = SafeHttpClient::new(OutboundPolicy {
        allow_private_upstreams: false,
        allowed_private_hosts: vec![],
    })
    .unwrap();
    let (result, other) = tokio::join!(
        observe(a, async {
            observe(
                b,
                http.send_json(
                    Method::GET,
                    &format!("{url}/v1/media/tasks/customer42"),
                    HeaderMap::new(),
                    None,
                ),
            )
            .await
            .unwrap();
            http.send_json(Method::POST, &missing, HeaderMap::new(), None)
                .await
        }),
        observe(
            c,
            private_off.send_json(Method::GET, &url, HeaderMap::new(), None)
        )
    );
    assert!(result.is_err() && other.is_err());
    let failed = one.try_recv().unwrap();
    assert_eq!(failed.status_code, 0);
    assert_eq!(failed.error_code, "connect_failed");
    assert!(failed.response_id.is_empty());
    let ok = two.try_recv().unwrap();
    assert_eq!(ok.path, "/v1/media/tasks/{id}");
    assert_eq!(ok.response_id, "rolled-id");
    assert_eq!(ok.request_kind, "poll");
    assert_eq!(three.try_recv().unwrap().error_code, "address_blocked");
    assert!(one.try_recv().is_err() && two.try_recv().is_err() && three.try_recv().is_err());
}

#[tokio::test]
async fn known_protocol_shapes_sanitize_ids_and_aggregate_cumulative_usage() {
    let stream = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-001\",\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":2}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"visible\"}}\n\n",
        "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":6}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let bad = json!({"responseId":"https://example.invalid/private","usageMetadata":{
        "promptTokenCount":7,"cachedContentTokenCount":2,"candidatesTokenCount":6},"error":{"code":"temp00"}});
    let completed = json!({"type":"response.completed","response":{"id":"resp-10","status":"completed",
        "output_text":"visible","usage":{"input_tokens":7,"output_tokens":6,"input_tokens_details":{"cached_tokens":2}}}});
    let url = fixture(vec![
        reply("Content-Type: text/event-stream", stream),
        reply("Content-Type: application/json", &bad.to_string()),
        reply("Content-Type: application/json", &completed.to_string()),
    ])
    .await;
    let (sink, mut calls) = recorder();
    observe(sink, async {
        let c = client();
        let options = json!({"config":{"capabilityConfig":{"text":{"streaming":true}}}});
        for protocol in ["claude-api", "gemini", "openai-response"] {
            let request = crate::text_protocol::TextRequest::prepare(
                protocol,
                &url,
                "hidden-source",
                "temp00",
                &[],
                false,
                "prompt",
                &options,
            )
            .unwrap();
            let result = request.send(&c, |_| async { Ok(()) }).await;
            if protocol == "gemini" {
                assert!(result.is_err())
            } else {
                assert_eq!(result.unwrap().text, "visible")
            }
        }
    })
    .await;
    let claude = calls.try_recv().unwrap();
    let gemini = calls.try_recv().unwrap();
    let responses = calls.try_recv().unwrap();
    assert_eq!(claude.response_id, "msg-001");
    assert_eq!(responses.response_id, "resp-10");
    assert_eq!(responses.path, "/v1/responses");
    assert!(calls.try_recv().is_err());
    assert_eq!(gemini.path, "/v1beta/models/{model}:streamGenerateContent");
    assert_eq!(gemini.error_code, "upstream_rejected");
    assert!(gemini.response_id.is_empty());
    for call in [claude, gemini, responses] {
        assert_eq!(
            (call.input_tokens, call.output_tokens, call.cached_tokens),
            (Some(7), Some(6), Some(2))
        );
    }
}
