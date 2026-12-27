//! HTTP request IDs are local. Accept an upstream trace ID, never a client
//! request ID, baggage, credentials, or unrestricted header content.
use crate::AppState;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue},
    middleware::Next,
    response::Response,
};
use beeftv_db::correlation::Ids;

fn one<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok()?.trim();
    values.next().is_none().then_some(first)
}

fn w3c(parent: &str) -> Option<&str> {
    let mut fields = parent.split('-');
    let version = fields.next()?;
    let trace = fields.next()?;
    let span = fields.next()?;
    let flags = fields.next()?;
    let hex = |s: &str, width: usize| {
        s.len() == width
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    };
    if !hex(version, 2)
        || version == "ff"
        || !hex(trace, 32)
        || !hex(span, 16)
        || !hex(flags, 2)
        || !trace.bytes().any(|b| b != b'0')
        || !span.bytes().any(|b| b != b'0')
        || (version == "00" && fields.next().is_some())
    {
        return None;
    }
    Some(trace)
}

pub(crate) async fn stamp(req: Request, next: Next) -> Response {
    let trace = one(req.headers(), "traceparent")
        .and_then(w3c)
        .or_else(|| one(req.headers(), "x-canvas-trace-id"))
        .unwrap_or_default();
    let ids = Ids::new(trace);
    let request_id = HeaderValue::from_str(&ids.request).expect("generated ASCII id");
    let trace_id = HeaderValue::from_str(&ids.trace).expect("validated ASCII id");
    let mut response = ids.scope(next.run(req)).await;
    response.headers_mut().insert("x-request-id", request_id);
    response.headers_mut().insert("x-canvas-trace-id", trace_id);
    response
}

pub(crate) async fn upstream(State(s): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let path = path.strip_prefix("/api").unwrap_or(path);
    let operation = match path
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default()
    {
        "ai" => "relay",
        "assistant" => "assistant",
        "ops" => "operation",
        "resources" => "resource",
        "media-upscale" => "upscale",
        "beeftv" => "connection",
        "tasks" => "task",
        "creation-runs" | "creation-conversations" => "creation",
        "projects" => "project",
        "canvas-workflows" | "canvas-workflow-runs" => "workflow",
        _ => return next.run(req).await,
    };
    beeftv_tasks::diagnostics::request(&s.db, &s.workspace_id, operation, next.run(req)).await
}
