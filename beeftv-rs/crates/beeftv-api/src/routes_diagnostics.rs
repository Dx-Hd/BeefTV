//! 管理员诊断。请求体、原始诊断异常和 ZIP 内容不写日志。
use crate::{ApiError, ApiResult, AppState, access::Account, ok};
use axum::{
    Extension,
    body::Bytes,
    extract::{DefaultBodyLimit, State, rejection::BytesRejection},
    http::{HeaderValue, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_domain::diagnostics::{self, Bundle, DiagnosticsReport, ExportRequest, Runtime};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/diagnostics", get(report))
        .route(
            "/diagnostics/environment",
            post(environment).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/diagnostics/preview", post(preview))
        .route("/diagnostics/export", post(export))
        .layer(DefaultBodyLimit::max(4 << 20))
        .layer(middleware::map_response(private))
}

async fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

type Actor = Option<Extension<Account>>;
type Body = Result<Bytes, BytesRejection>;
fn authorize(s: &AppState, actor: Actor) -> Result<(), AppError> {
    if s.workspace_id.trim().is_empty() {
        return Err(AppError::unauthorized("本地工作区尚未初始化"));
    }
    if s.security.require_auth && !actor.is_some_and(|a| a.is_admin && !a.id.is_empty()) {
        return Err(AppError::forbidden("仅管理员可读取诊断信息"));
    }
    Ok(())
}

fn input<T: DeserializeOwned>(body: Body) -> Result<T, AppError> {
    let bytes =
        body.map_err(|e| AppError::new(e.status().as_u16(), "无法读取诊断请求，请检查请求大小"))?;
    serde_json::from_slice(&bytes).map_err(|_| AppError::bad_request("诊断请求格式无效"))
}

fn runtime(s: &AppState) -> Runtime {
    Runtime::snapshot(&s.worker, s.agent.runtime_generation(), s.agent.desktop)
}

async fn report(State(s): State<AppState>, actor: Actor) -> ApiResult<DiagnosticsReport> {
    authorize(&s, actor)?;
    Ok(ok(diagnostics::build_diagnostics_report(
        &s.db,
        &s.workspace_id,
        &s.plugin_registry,
    )
    .await?))
}

#[derive(Deserialize)]
struct Options {
    #[serde(default)]
    repair: bool,
}
async fn environment(State(s): State<AppState>, actor: Actor, body: Body) -> ApiResult<Value> {
    authorize(&s, actor)?;
    let request: Options = input(body)?;
    Ok(ok(diagnostics::environment(
        &s.db,
        &runtime(&s),
        request.repair,
    )
    .await))
}

async fn collect(s: AppState, actor: Actor, body: Body) -> Result<Bundle, AppError> {
    authorize(&s, actor)?;
    let request: ExportRequest = input(body)?;
    diagnostics::collect(&s.db, &s.workspace_id, &runtime(&s), request).await
}

async fn preview(State(s): State<AppState>, actor: Actor, body: Body) -> ApiResult<Value> {
    Ok(ok(collect(s, actor, body).await?.preview))
}

fn archive(bundle: Bundle) -> Result<Vec<u8>, AppError> {
    let mut output = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in bundle.files {
        output
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .map_err(AppError::internal)?;
        output.write_all(&bytes).map_err(AppError::internal)?;
    }
    let bytes = output.finish().map_err(AppError::internal)?.into_inner();
    if bytes.len() > 10 << 20 {
        return Err(AppError::new(413, "诊断包过大，请缩小时间范围。"));
    }
    Ok(bytes)
}

async fn export(State(s): State<AppState>, actor: Actor, body: Body) -> Result<Response, ApiError> {
    let bundle = collect(s, actor, body).await?;
    let headers = [
        (header::CONTENT_TYPE.as_str(), "application/zip".to_owned()),
        (
            header::CONTENT_DISPOSITION.as_str(),
            format!("attachment; filename=\"{}\"", bundle.filename),
        ),
        ("x-diagnostic-bundle-id", bundle.id.clone()),
        (
            "x-diagnostic-schema-version",
            diagnostics::SCHEMA_VERSION.to_string(),
        ),
    ];
    let bytes = tokio::task::spawn_blocking(move || archive(bundle))
        .await
        .map_err(AppError::internal)??;
    Ok((headers, bytes).into_response())
}
