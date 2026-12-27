//! Per-task, opt-in evidence for physical HTTP calls. Only fixed classifications
//! and vetted scalar metadata cross the boundary into the application's recorder.
mod metadata;
mod route;
#[cfg(test)]
pub(crate) mod tests;

use crate::{client::ProviderClientError, outbound::OutboundError};
use futures::future::BoxFuture;
use reqwest::{Method, Response, Url, header::HeaderMap};
use serde_json::Value;
use std::{cell::RefCell, future::Future, sync::Arc, time::Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Create,
    Poll,
    Upload,
    Download,
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Call {
    pub method: String,
    pub request_kind: String,
    pub api_format: String,
    pub path: String,
    pub status_code: u16,
    pub duration_ms: i64,
    pub started_at: String,
    pub response_id: String,
    pub error_code: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
}

pub type Recorder = Arc<dyn Fn(Call) -> BoxFuture<'static, ()> + Send + Sync>;

tokio::task_local! {
    static CURRENT: Recorder;
    static PARSING: Option<Buffer>;
}

/// Scope the recorder to polls of this future. Nested observations replace the
/// outer recorder for that call, and unrelated Tokio tasks cannot inherit it.
pub async fn observe<F: Future>(recorder: Recorder, future: F) -> F::Output {
    CURRENT.scope(recorder, PARSING.scope(None, future)).await
}

struct Buffer {
    kind: Kind,
    pending: RefCell<Option<Observation>>,
}

/// Wrap one exchange, including its normal parser. Repeated calls (e.g. in a
/// poll loop) each need their own scope. Redirect hops are emitted separately.
pub async fn capture<T, E>(kind: Kind, future: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    if CURRENT.try_with(|_| ()).is_err() {
        return future.await;
    }
    let buffer = Buffer {
        kind,
        pending: RefCell::new(None),
    };
    PARSING
        .scope(Some(buffer), async move {
            let result = future.await;
            let pending = PARSING.with(|b| b.as_ref().and_then(|b| b.pending.take()));
            if let Some(mut item) = pending {
                if result.is_err() && item.call.error_code.is_empty() {
                    item.call.error_code = "response_failed".into();
                }
                item.publish().await;
            }
            result
        })
        .await
}

/// Extract only allowlisted scalar values from an already parsed response.
/// SSE snapshots update the latest cumulative counts, never add them up.
pub fn metadata(value: &Value) {
    let _ = PARSING.try_with(|state| {
        let Some(state) = state else { return };
        let mut slot = state.pending.borrow_mut();
        if let Some(item) = slot.as_mut() {
            for v in [
                value,
                &value["response"],
                &value["data"],
                &value["ResponseMetadata"],
            ] {
                item.filter.fields(v, &mut item.call)
            }
            if value["type"] == "message_start" {
                item.filter.fields(&value["message"], &mut item.call);
            }
        }
    });
}

pub(crate) fn chat_fields(id: Value, usage: Value, error: Value) {
    if PARSING.try_with(Option::is_some).unwrap_or_default() {
        let payload = serde_json::Map::from_iter([
            ("id".into(), id),
            ("usage".into(), usage),
            ("error".into(), error),
        ]);
        metadata(&Value::Object(payload));
    }
}

pub(crate) async fn parsed<T>(
    kind: Kind,
    future: impl Future<Output = Result<T, ProviderClientError>>,
) -> Result<T, ProviderClientError> {
    capture(kind, async move {
        let result = future.await;
        if let Err(err) = &result {
            response_failure(err)
        }
        result
    })
    .await
}

fn response_failure(err: &ProviderClientError) {
    let _ = PARSING.try_with(|state| {
        let Some(state) = state else { return };
        let mut slot = state.pending.borrow_mut();
        if let Some(item) = slot.as_mut().filter(|item| item.call.error_code.is_empty()) {
            item.call.error_code = transport_code(err).into();
        }
    });
}

fn transport_code(err: &ProviderClientError) -> &'static str {
    use ProviderClientError::*;
    match err {
        Http(e) if e.is_timeout() => "upstream_timeout",
        Http(e) if e.is_connect() => "connect_failed",
        Http(e) if e.is_builder() => "invalid_request",
        Http(e) if e.is_body() || e.is_decode() => "response_interrupted",
        Http(_) => "transport_failed",
        Outbound(OutboundError::InvalidUrl(_)) => "address_unavailable",
        Outbound(_) => "address_blocked",
        InvalidRedirect => "invalid_redirect",
        UpstreamStatus { .. } => "upstream_http_error",
        PayloadTooLarge => "payload_too_large",
        Parse(_) => "invalid_response",
        Cancelled => "request_cancelled",
    }
}

struct Observation {
    recorder: Option<Recorder>,
    start: Instant,
    call: Call,
    filter: metadata::Filter,
}

impl Observation {
    fn result(&mut self, result: &Result<Response, ProviderClientError>) {
        match result {
            Err(e) => self.call.error_code = transport_code(e).into(),
            Ok(response) => {
                self.call.status_code = response.status().as_u16();
                self.filter.headers(response.headers(), &mut self.call);
                if response.status().is_client_error() || response.status().is_server_error() {
                    self.call.error_code = "upstream_http_error".into();
                }
            }
        }
    }

    fn dispatch(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let recorder = self.recorder.take()?;
        self.call.duration_ms = i64::try_from(self.start.elapsed().as_millis()).unwrap_or(i64::MAX);
        let event = std::mem::take(&mut self.call);
        // A callback has no access to the active capture and cannot recursively
        // log itself. A cancelled caller can't retract an already observed call.
        Some(
            tokio::runtime::Handle::try_current()
                .ok()?
                .spawn(async move { recorder(event).await }),
        )
    }

    async fn publish(mut self) {
        if let Some(delivery) = self.dispatch() {
            let _ = delivery.await;
        }
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        if self.recorder.is_some() {
            if self.call.error_code.is_empty() {
                self.call.error_code = "request_cancelled".into();
            }
            // A dropped future has no async continuation. Preserve the already
            // sent attempt without extending the task's cancellation deadline.
            drop(self.dispatch());
        }
    }
}

pub(crate) struct Attempt(Option<Observation>);

impl Attempt {
    pub(crate) fn start(method: &Method, url: &Url, headers: &HeaderMap) -> Self {
        let Ok(recorder) = CURRENT.try_with(Arc::clone) else {
            return Self(None);
        };
        let hint = PARSING
            .try_with(|scope| {
                scope
                    .as_ref()
                    .filter(|b| b.pending.borrow().is_none())
                    .map(|b| b.kind)
            })
            .ok()
            .flatten();
        let (kind, format, path) = route::classify(method, url, hint);
        let call = Call {
            method: route::method(method).into(),
            request_kind: kind.name().into(),
            api_format: format.into(),
            path: path.into(),
            started_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            ..Call::default()
        };
        Self(Some(Observation {
            recorder: Some(recorder),
            start: Instant::now(),
            call,
            filter: metadata::Filter::new(url, headers),
        }))
    }

    pub(crate) async fn send(
        self,
        future: impl Future<Output = Result<Response, ProviderClientError>>,
    ) -> Result<Response, ProviderClientError> {
        let result = future.await;
        if let Some(mut item) = self.0 {
            item.result(&result);
            let mut pending = Some(item);
            if result
                .as_ref()
                .is_ok_and(|res| !res.status().is_redirection())
            {
                let _ = PARSING.try_with(|scope| {
                    if let Some(buffer) = scope {
                        let mut slot = buffer.pending.borrow_mut();
                        if slot.is_none() {
                            *slot = pending.take();
                        }
                    }
                });
            }
            if let Some(item) = pending {
                item.publish().await;
            }
        }
        result
    }
}
