use super::*;
use crate::ApiError;
use axum::{body::Body, http::header, response::Response};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct FileQuery {
    path: String,
}
#[derive(Deserialize)]
pub(super) struct Search {
    q: String,
}

pub(super) async fn files(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let (data, _) = skills::read(&s.db, &s.workspace_id, &id, skills::Read::Manifest)
        .await
        .map_err(error)?;
    Ok(ok(json!({"files":data.files})))
}

async fn file(s: &AppState, id: &str, path: String) -> Result<(package::File, Vec<u8>), AppError> {
    let (data, _) = skills::read(&s.db, &s.workspace_id, id, skills::Read::File(path.clone()))
        .await
        .map_err(error)?;
    let meta = data
        .files
        .into_iter()
        .find(|f| f.path == path)
        .ok_or_else(|| error(package::mismatch()))?;
    Ok((meta, data.selected))
}

pub(super) async fn preview(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Value> {
    let (meta, bytes) = file(&s, &id, q.path).await?;
    let binary = !meta.preview();
    let content = if binary {
        String::new()
    } else {
        if meta.size > package::MAX_PREVIEW {
            return Err(AppError::bad_request("文件超过 512KB，请下载后查看").into());
        }
        String::from_utf8(bytes)
            .map_err(|_| AppError::bad_request("文件不是 UTF-8 文本，请下载后查看"))?
    };
    Ok(ok(
        json!({"file":{"file":meta,"content":content,"binary":binary}}),
    ))
}

pub(super) async fn raw(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let (meta, bytes) = file(&s, &id, q.path).await?;
    let name = meta.path.rsplit('/').next().unwrap_or("file");
    let encoded = url::form_urlencoded::byte_serialize(name.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    Ok(Response::builder()
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::CONTENT_TYPE, meta.mime_type)
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox",
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename*=UTF-8''{encoded}"),
        )
        .body(Body::from(bytes))
        .map_err(AppError::internal)?)
}

// 整包校验通过后才发送响应。分段编码时按 3 字节对齐，避免大包同时常驻原始内容和多份 Base64。
pub(super) async fn bundle(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (mut data, release) = skills::read(&s.db, &s.workspace_id, &id, skills::Read::Bundle)
        .await
        .map_err(error)?;
    let mut metadata = json!({"skillId":data.pin.skill_id,"versionId":data.pin.version_id,"name":data.pin.skill_name,
        "version":data.pin.version,"contentHash":data.pin.content_hash,"description":data.description});
    if let Some(release) = release {
        metadata["marketRelease"] = release
    }
    let mut start = String::from("{\"code\":0,\"msg\":\"ok\",\"data\":{\"bundle\":");
    start.push_str(&metadata.to_string());
    start.pop();
    start.push_str(",\"files\":[");
    let mut blocks = Vec::with_capacity(data.files.len());
    for (i, file) in data.files.into_iter().enumerate() {
        let bytes = data
            .contents
            .remove(&file.path)
            .ok_or_else(|| error(package::mismatch()))?;
        let mut prefix = if i == 0 { String::new() } else { ",".into() };
        prefix.push_str(&json!({"path":file.path,"mimeType":file.mime_type}).to_string());
        prefix.pop();
        prefix.push_str(",\"contentBase64\":\"");
        blocks.push((prefix, bytes));
    }
    let entries = blocks.into_iter().flat_map(|(prefix, body)| {
        let mut chunks = body.into_iter();
        let content = std::iter::from_fn(move || {
            let n = chunks.len().min(48 * 1024);
            if n == 0 {
                return None;
            }
            let encoded = BASE64.encode(&chunks.as_slice()[..n]);
            chunks.nth(n - 1);
            Some(encoded)
        });
        std::iter::once(prefix)
            .chain(content)
            .chain(std::iter::once("\"}".into()))
    });
    let output = std::iter::once(start)
        .chain(entries)
        .chain(std::iter::once("]}}}".into()))
        .map(Ok::<_, std::convert::Infallible>);
    Ok(Response::builder()
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(futures::stream::iter(output)))
        .map_err(AppError::internal)?)
}

pub(super) async fn search(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<Search>,
) -> ApiResult<Value> {
    let text = q.q.trim();
    if text.is_empty() || text.chars().count() > 120 {
        return Err(AppError::bad_request("搜索关键词必须为 1-120 个字符").into());
    }
    let needle = text.to_lowercase();
    let (data, _) = skills::read(&s.db, &s.workspace_id, &id, skills::Read::Search)
        .await
        .map_err(error)?;
    let results=tokio::task::spawn_blocking(move||{
        let mut out=Vec::new();
        for (path,bytes) in data.contents{
            if let Ok(text)=std::str::from_utf8(&bytes){
                for (i,line) in text.lines().enumerate(){
                    if line.to_lowercase().contains(&needle){
                        out.push(json!({"path":path,"line":i+1,"snippet":line.trim().chars().take(240).collect::<String>()}));
                        if out.len()==50{return out}
                    }
                }
            }
        }
        out
    }).await.map_err(AppError::internal)?;
    Ok(ok(json!({"results":results})))
}
