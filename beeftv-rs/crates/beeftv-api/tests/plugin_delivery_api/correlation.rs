use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use std::io::{Cursor, Read};
use tower::ServiceExt;

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

async fn send(
    app: &Router,
    builder: axum::http::request::Builder,
    data: Option<&Value>,
    expected: StatusCode,
) -> (HeaderMap, Vec<u8>) {
    let res = app
        .clone()
        .oneshot(
            builder
                .header("content-type", "application/json")
                .body(data.map(|s| Body::from(s.to_string())).unwrap_or_default())
                .unwrap(),
        )
        .await
        .unwrap();
    let (meta, body) = res.into_parts();
    let bytes = to_bytes(body, 16 << 20).await.unwrap();
    assert_eq!(meta.status, expected);
    assert!(!meta.headers["x-request-id"].is_empty());
    assert!(!meta.headers["x-canvas-trace-id"].is_empty());
    (meta.headers, bytes.to_vec())
}

#[tokio::test]
async fn failure_is_linked_from_inbound_headers_to_redacted_upstream_zip_evidence() {
    let s = Workspace::start().await;
    let job = s.request("image", "openai-image", "moderation", json!({}));
    let (headers, response) = send(
        &s.app,
        Request::post("/api/tasks")
            .header("x-request-id", "forged-by-client")
            .header("traceparent", PARENT)
            .header("x-canvas-trace-id", "lower-precedence"),
        Some(&job),
        StatusCode::OK,
    )
    .await;
    let request = headers["x-request-id"].to_str().unwrap();
    assert!(request.starts_with("req-") && request != "forged-by-client");
    assert_eq!(headers["x-canvas-trace-id"], TRACE);
    let row: Value = serde_json::from_slice(&response).unwrap();
    let id = row["data"]["id"].as_str().unwrap();
    assert_eq!(row["data"]["requestId"], request);
    let task = s.wait(id).await;
    assert_eq!(task["status"], "failed");
    assert_eq!(task["traceId"], TRACE);
    assert_eq!(task["requestId"], request);
    let (replay, body) = send(
        &s.app,
        Request::post("/api/tasks").header("x-canvas-trace-id", "new-request"),
        Some(&job),
        StatusCode::OK,
    )
    .await;
    assert_ne!(headers["x-request-id"], replay["x-request-id"]);
    assert_eq!(replay["x-canvas-trace-id"], "new-request");
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["data"]["id"],
        id
    );
    assert_eq!(s.server.count(), 1);

    let (_, body) = send(
        &s.app,
        Request::get(format!("/api/tasks/{id}/logs")),
        None,
        StatusCode::OK,
    )
    .await;
    let logs = serde_json::from_slice::<Value>(&body).unwrap()["data"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        logs.len() >= 2
            && logs
                .iter()
                .all(|r| r["traceId"] == TRACE && r["requestId"] == request)
    );
    type Entry = (String, String, String, i64, String, String, String, i64);
    let raw:Vec<Entry>=sqlx::query_as(
        "SELECT trace_id,request_id,status,status_code,provider_request_id,method,request_kind,duration_ms
         FROM api_call_logs WHERE user_id=? AND task_id=? AND request_body IS NULL AND response_body IS NULL AND upstream_url IS NULL")
        .bind(&s.owner).bind(id).fetch_all(s.db.pool()).await.unwrap();
    assert_eq!(raw.len(), 1, "{raw:?}");
    let (trace, req, status, code, provider, method, kind, ms) = &raw[0];
    assert_eq!(
        (trace.as_str(), req.as_str(), status.as_str(), *code),
        (TRACE, request, "failed", 400)
    );
    assert_eq!(
        (provider.as_str(), method.as_str(), kind.as_str()),
        ("fixture-response-27", "POST", "create")
    );
    assert!(*ms >= 0);

    let (_, bytes) = send(
        &s.app,
        Request::post("/api/diagnostics/export"),
        Some(&json!({"taskId":id})),
        StatusCode::OK,
    )
    .await;
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut records = std::collections::HashMap::new();
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        for needle in [
            TRACE,
            request,
            id,
            "fixture-response-27",
            "synthetic-delivery-key",
            "test-private-marker",
            "private-error-data",
            "127.0.0.1",
            "private-result-param",
            "forged-by-client",
        ] {
            assert!(!text.contains(needle), "unmasked data in {}", file.name());
        }
        if matches!(
            file.name(),
            "backend/tasks.jsonl" | "backend/task-logs.jsonl" | "backend/upstream-calls.jsonl"
        ) {
            let rows: Vec<Value> = text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            records.insert(file.name().to_owned(), rows);
        }
    }
    let item = &records["backend/tasks.jsonl"][0];
    let calls = &records["backend/upstream-calls.jsonl"];
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["statusCode"], 400);
    assert!(
        calls[0]["providerRequestId"]
            .as_str()
            .unwrap()
            .starts_with("ref_")
    );
    for v in records["backend/task-logs.jsonl"].iter().chain(calls) {
        assert_eq!(v["taskId"], item["id"]);
        for key in ["requestId", "traceId"] {
            assert!(v[key].as_str().unwrap().starts_with("ref_"));
            assert_eq!(v[key], item[key]);
        }
    }
    s.finish().await;
}

#[tokio::test]
async fn rejection_and_browser_requests_receive_clean_distinct_header_pairs() {
    let s = Workspace::start().await;
    let invalid = |trace: &str| {
        Request::get("/api/tasks/missing")
            .header(
                "traceparent",
                "00-00000000000000000000000000000000-00f067aa0ba902b7-00",
            )
            .header("x-canvas-trace-id", trace)
    };
    let (one, _) = send(
        &s.app,
        invalid("group.123:try_2"),
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(one["x-canvas-trace-id"], "group.123:try_2");
    for v in [
        "https://invalid.test?secret",
        "sk-test-only-value",
        "two words",
        &"x".repeat(97),
    ] {
        let (other, _) = send(&s.app, invalid(v), None, StatusCode::NOT_FOUND).await;
        assert_ne!(other["x-request-id"], one["x-request-id"]);
        assert_ne!(other["x-canvas-trace-id"], v);
        assert_eq!(other["x-canvas-trace-id"].len(), 32);
    }
    let (dup, _) = send(
        &s.app,
        invalid("a").header("x-canvas-trace-id", "b"),
        None,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(dup["x-canvas-trace-id"].len(), 32);
    let (cors, _) = send(
        &s.app,
        Request::get("/api/health").header("origin", "http://localhost:9988"),
        None,
        StatusCode::OK,
    )
    .await;
    let visible = cors["access-control-expose-headers"].to_str().unwrap();
    assert!(visible.contains("x-request-id") && visible.contains("x-canvas-trace-id"));
    s.finish().await;
}
