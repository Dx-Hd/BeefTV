//! 团队画布的项目、角色和文档接口。画布与项目的关联在数据库事务中再次核对。
mod packages;
pub(crate) use beeftv_providers::client::validate_json_keys;

use crate::{ApiError, ApiResult, AppState, ok, routes_team_workspace::team_scope};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::HeaderMap,
    routing::{get, patch, put},
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::repo_team_projects::{self as projects, Change, ProjectError};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

impl From<ProjectError> for ApiError {
    fn from(error: ProjectError) -> Self {
        let reason = error.to_string();
        Self(match error {
            ProjectError::Invalid(_) => AppError::bad_request(reason),
            ProjectError::NotFound => AppError::not_found(reason),
            ProjectError::Conflict(_) => AppError::conflict(reason),
            ProjectError::SourceChanged => AppError::conflict(reason).with_reason(
                ErrorReason::Custom("team_canvas_copy_source_changed".into()),
            ),
            ProjectError::Json(_) | ProjectError::Sql(_) => AppError::internal(error),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    canvas_id: String,
    version_id: Option<String>,
}

fn style_url(raw: &str) -> String {
    let relative = raw.starts_with('/') && !raw.starts_with("//");
    let value = if relative {
        format!("https://local.invalid{raw}")
    } else {
        raw.to_owned()
    };
    let Ok(mut url) = Url::parse(&value) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.password().is_some()
        || !url.username().is_empty()
        || raw.contains('\\')
        || (url.path().starts_with("/api/") && !url.path().starts_with("/api/team/"))
    {
        return String::new();
    }
    url.set_query(None);
    url.set_fragment(None);
    if relative {
        url.path().to_owned()
    } else {
        url.to_string()
    }
}

fn clean_style(raw: &str) -> Result<String, AppError> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    let mut profile: Value =
        serde_json::from_str(raw).map_err(|_| AppError::bad_request("项目画风格式无效"))?;
    let fields = profile
        .as_object_mut()
        .ok_or_else(|| AppError::bad_request("项目画风格式无效"))?;
    fields.retain(|k, v| {
        !v.is_null()
            && matches!(
                k.as_str(),
                "schemaVersion"
                    | "presetId"
                    | "title"
                    | "description"
                    | "tags"
                    | "prompt"
                    | "negativePrompt"
                    | "coverUrl"
                    | "sourceProfileId"
                    | "selection"
                    | "assets"
                    | "executionPolicy"
                    | "source"
                    | "revision"
            )
    });
    if let Some(choices) = fields.get_mut("selection").and_then(Value::as_object_mut) {
        choices.retain(|k, v| {
            matches!(k.as_str(), "world" | "medium" | "tone" | "character") && v.is_string()
        });
    }
    if let Some(url) = fields.get_mut("coverUrl") {
        *url = json!(style_url(url.as_str().unwrap_or("")));
    }
    fields.entry("tags").or_insert_with(|| json!([]));
    fields
        .entry("executionPolicy")
        .or_insert_with(|| json!("compatible-fallback"));
    if let Some(assets) = fields.get_mut("assets") {
        for asset in assets
            .as_array_mut()
            .ok_or_else(|| AppError::bad_request("画风资产格式无效"))?
        {
            let obj = asset
                .as_object_mut()
                .ok_or_else(|| AppError::bad_request("画风资产格式无效"))?;
            obj.retain(|k, v| {
                !v.is_null()
                    && matches!(
                        k.as_str(),
                        "id" | "kind"
                            | "provider"
                            | "title"
                            | "enabled"
                            | "sourceId"
                            | "sourceUrl"
                            | "model"
                            | "version"
                            | "baseModels"
                            | "triggerWords"
                            | "promptFragment"
                            | "weight"
                            | "parameters"
                            | "referenceUrls"
                            | "referenceResourceIds"
                            | "status"
                            | "license"
                    )
            });
            if let Some(parameters) = obj.get_mut("parameters").and_then(Value::as_object_mut) {
                parameters
                    .retain(|k, _| matches!(k.as_str(), "sampler" | "steps" | "cfg" | "size"));
            }
            if let Some(license) = obj.get_mut("license").and_then(Value::as_object_mut) {
                license.retain(|k, _| matches!(k.as_str(), "commercial" | "source" | "note"));
                if let Some(v) = license.get_mut("source")
                    && let Some(raw) = v.as_str()
                    && (raw.starts_with('/') || raw.contains("://"))
                {
                    *v = json!(style_url(raw));
                }
            }
            if let Some(url) = obj.get_mut("sourceUrl") {
                *url = json!(style_url(url.as_str().unwrap_or("")));
            }
            if let Some(urls) = obj.get_mut("referenceUrls").and_then(Value::as_array_mut) {
                *urls = urls
                    .iter()
                    .filter_map(Value::as_str)
                    .map(style_url)
                    .filter(|s| !s.is_empty())
                    .map(Value::String)
                    .collect();
            }
            if asset["status"] == "validated"
                && ((asset["kind"] == "lora"
                    && ["sourceId", "sourceUrl"]
                        .iter()
                        .all(|k| asset[*k].as_str().is_none_or(str::is_empty)))
                    || (asset["kind"] == "reference"
                        && ["referenceUrls", "referenceResourceIds"]
                            .iter()
                            .all(|k| asset[*k].as_array().is_none_or(Vec::is_empty))))
            {
                asset["status"] = json!("unavailable");
            }
        }
    }
    beeftv_core::model_config::hide(&mut profile);
    Ok(profile.to_string())
}

async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<String>,
    Query(q): Query<Scope>,
) -> ApiResult<Value> {
    let s = team_scope(&state, &headers, false).await?;
    let mut result = projects::detail(s.db.pool(), &s.workspace_id, &q.canvas_id, &project).await?;
    let style = clean_style(result["project"]["styleProfileJson"].as_str().unwrap_or(""))
        .unwrap_or_default();
    result["project"]["styleProfileJson"] = json!(style);
    Ok(ok(result))
}

async fn unit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<Scope>,
) -> ApiResult<Value> {
    let s = team_scope(&state, &headers, false).await?;
    Ok(ok(projects::unit(
        s.db.pool(),
        &s.workspace_id,
        &q.canvas_id,
        &project,
        &id,
    )
    .await?))
}

async fn style(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let s = team_scope(&state, &headers, true).await?;
    let read = |key: &str| {
        body[key]
            .as_str()
            .ok_or_else(|| AppError::bad_request("请提供完整的画风信息"))
    };
    let revision = body["revision"]
        .as_i64()
        .ok_or_else(|| AppError::bad_request("缺少项目版本"))?;
    let preset = read("stylePresetId")?;
    let profile = clean_style(read("styleProfileJson")?)?;
    Ok(ok(projects::update_style(
        s.db.pool(),
        &s.workspace_id,
        read("canvasId")?,
        &project,
        revision,
        preset,
        &profile,
    )
    .await?))
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<String>,
    Query(q): Query<Scope>,
) -> ApiResult<Value> {
    let s = team_scope(&state, &headers, false).await?;
    Ok(ok(projects::characters(
        s.db.pool(),
        &s.workspace_id,
        &q.canvas_id,
        &project,
    )
    .await?))
}

async fn voices(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<String>,
    Query(q): Query<Scope>,
) -> ApiResult<Value> {
    let s = team_scope(&state, &headers, false).await?;
    Ok(ok(projects::voices(
        s.db.pool(),
        &s.workspace_id,
        &q.canvas_id,
        &project,
    )
    .await?))
}

async fn character(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<Scope>,
) -> ApiResult<Value> {
    let s = team_scope(&state, &headers, false).await?;
    Ok(ok(projects::character(
        s.db.pool(),
        &s.workspace_id,
        &q.canvas_id,
        &project,
        &id,
        q.version_id.as_deref(),
    )
    .await?))
}

async fn edit(
    s: AppState,
    h: HeaderMap,
    p: String,
    id: String,
    action: Change,
    body: Value,
) -> ApiResult<Value> {
    let s = team_scope(&s, &h, true).await?;
    Ok(ok(projects::edit_character(
        s.db.pool(),
        &s.workspace_id,
        &p,
        &id,
        action,
        body,
    )
    .await?))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/team/projects/{id}/canvas-detail", get(detail))
        .route("/team/projects/{id}/units/{unit}", get(unit))
        .route("/team/projects/{id}/canvas-style", patch(style))
        .route("/team/projects/{id}/voice-profiles", get(voices))
        .route(
            "/team/projects/{id}/characters",
            get(list).post(|State(s), h, Path(p), Json(b)| {
                edit(s, h, p, String::new(), Change::Create, b)
            }),
        )
        .route(
            "/team/projects/{id}/characters/{asset}",
            get(character)
                .patch(|State(s), h, Path((p, a)), Json(b)| edit(s, h, p, a, Change::Edit, b)),
        )
        .route(
            "/team/projects/{id}/characters/{asset}/representations",
            put(|State(s), h, Path((p, a)), Json(b)| edit(s, h, p, a, Change::Images, b)),
        )
        .route(
            "/team/projects/{id}/characters/{asset}/voice",
            put(|State(s), h, Path((p, a)), Json(b)| edit(s, h, p, a, Change::Bind, b)).delete(
                |State(s), h, Path((p, a)), Query(q): Query<Scope>| {
                    edit(
                        s,
                        h,
                        p,
                        a,
                        Change::Unbind,
                        json!({"canvasId":q.canvas_id,"versionId":q.version_id}),
                    )
                },
            ),
        )
        .layer(DefaultBodyLimit::max(1 << 20))
        .merge(packages::routes())
}
