//! Carry request identity into workers even after the original HTTP future has
//! finished. Recording is best effort and cannot change a paid call's outcome.
use beeftv_db::{
    Database,
    correlation::{self, Attribution, Ids, Upstream},
    models::TaskRow,
};
use beeftv_providers::evidence::{self, Recorder};
use std::{future::Future, sync::Arc, time::Duration};

tokio::task_local! {static SINK:Recorder;}

fn recorder(db: &Database, attribution: Attribution) -> Recorder {
    let pool = db.pool().clone();
    let a = Arc::new(attribution);
    Arc::new(move |v| {
        let a = a.clone();
        let pool = pool.clone();
        Box::pin(async move {
            let call = Upstream {
                method: &v.method,
                kind: &v.request_kind,
                format: &v.api_format,
                path: &v.path,
                status_code: v.status_code,
                duration_ms: v.duration_ms,
                started_at: &v.started_at,
                provider_id: &v.response_id,
                error_code: &v.error_code,
                input_tokens: v.input_tokens,
                output_tokens: v.output_tokens,
                cached_tokens: v.cached_tokens,
            };
            if !matches!(
                tokio::time::timeout(
                    Duration::from_millis(350),
                    correlation::record(&pool, &a, call)
                )
                .await,
                Ok(Ok(()))
            ) {
                tracing::warn!("上游调用摘要未能及时写入");
            }
        })
    })
}

fn observe<F: Future + Send>(
    ids: Ids,
    recorder: Recorder,
    f: F,
) -> impl Future<Output = F::Output> + Send {
    ids.scope(SINK.scope(recorder.clone(), evidence::observe(recorder, f)))
}

/// Only explicit children of the current operation inherit the scope.
pub fn child<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let ids = Ids::current();
    let current = SINK.try_with(Clone::clone).ok();
    // Do not move an entire workflow or streaming handler through each nested scope.
    let future = Box::pin(future);
    tokio::spawn(async move {
        if let Some(s) = current {
            observe(ids, s, future).await
        } else {
            ids.scope(future).await
        }
    })
}

pub fn request<F: Future + Send>(
    db: &Database,
    user: &str,
    operation: &str,
    f: F,
) -> impl Future<Output = F::Output> + Send + use<F> {
    let ids = Ids::current();
    let sink = recorder(
        db,
        Attribution {
            ids: ids.clone(),
            user: user.to_owned(),
            task: String::new(),
            capability: operation.to_owned(),
            operation: operation.to_owned(),
            model: String::new(),
            channel: String::new(),
            provider_id: String::new(),
        },
    );
    observe(ids, sink, f)
}

pub fn task<F: Future + Send>(
    db: &Database,
    t: &TaskRow,
    f: F,
) -> impl Future<Output = F::Output> + Send + use<F> {
    let ids = Ids::task(&t.request_id, &t.trace_id);
    let sink = recorder(
        db,
        Attribution {
            ids: ids.clone(),
            user: t.user_id.clone(),
            task: t.id.clone(),
            capability: t
                .task_type
                .trim_start_matches("team_")
                .trim_start_matches("canvas_")
                .into(),
            operation: t.operation.clone(),
            model: t.model.clone(),
            channel: t.provider.clone(),
            provider_id: t.provider_request_id.clone(),
        },
    );
    observe(ids, sink, f)
}
