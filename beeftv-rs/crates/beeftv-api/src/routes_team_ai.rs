//! 成员凭据决定团队和权限，模型、价格、提示词和写入目标由服务端复核。
mod assistant;
mod attachments;
mod generation;
mod model;
mod prompts;
mod runtime;
mod storyboard;
mod tools;
use crate::{ApiResult, AppState, ok, routes_team_workspace::resolve_active_team_and_member};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasProjectRow, TeamMemberRow},
    repo, repo_team_ai as ai,
};
pub(crate) use generation::skills;
use serde_json::{Value, json};

async fn member(
    s: &AppState,
    h: &HeaderMap,
    write: bool,
    admin: bool,
) -> Result<TeamMemberRow, AppError> {
    if h.get_all("authorization").iter().count() != 1 {
        return Err(AppError::unauthorized("需提供唯一的团队成员会话"));
    }
    let (_, actor) = resolve_active_team_and_member(s, h).await?;
    match actor.role.as_str() {
        "admin" | "owner" => Ok(actor),
        "member" | "editor" if !admin => Ok(actor),
        "viewer" if !write && !admin => Ok(actor),
        _ => Err(AppError::forbidden("当前成员无权执行此操作")),
    }
}

fn valid_id(id: &str, max: usize) -> bool {
    !id.is_empty() && id.trim() == id && id.len() <= max && !id.chars().any(char::is_control)
}

async fn character(
    s: &AppState,
    row: &CanvasProjectRow,
    key: &str,
    version: &str,
) -> Result<Value, AppError> {
    let v = beeftv_db::repo_team_projects::character(
        s.db.pool(),
        &row.user_id,
        &row.id,
        &row.project_id,
        key,
        Some(version),
    )
    .await
    .map_err(|_| AppError::conflict("角色版本或项目授权已变化"))?;
    Ok(
        json!({"id":v["asset"]["id"],"name":v["asset"]["title"],"version":v["character"]["versionId"],"definition":v["character"]["definition"]}),
    )
}

async fn canvas(
    s: &AppState,
    m: &TeamMemberRow,
    id: &str,
) -> Result<(CanvasProjectRow, Value), AppError> {
    if !valid_id(id, 80) {
        return Err(AppError::bad_request("画布编号无效"));
    }
    let row = repo::get_canvas_project(s.db.pool(), &m.team_id, id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("未找到当前团队画布"))?;
    let mut doc: Value =
        serde_json::from_str(&row.payload_json).map_err(|_| AppError::conflict("画布内容损坏"))?;
    if !doc.is_object() || row.revision < 1 {
        return Err(AppError::conflict("画布版本异常"));
    }
    doc["revision"] = json!(row.revision);
    Ok((row, doc))
}

async fn catalog(State(s): State<AppState>, h: HeaderMap) -> ApiResult<Value> {
    let m = member(&s, &h, false, false).await?;
    let rows = ai::list_skills(s.db.pool(), &m.team_id, &m.id, None, false).await?;
    Ok(ok(json!({"skills":rows})))
}
async fn candidates(State(s): State<AppState>, h: HeaderMap) -> ApiResult<Value> {
    let m = member(&s, &h, false, true).await?;
    let rows = ai::list_skills(s.db.pool(), &m.team_id, &m.id, None, true).await?;
    Ok(ok(json!({"skills":rows})))
}
async fn grants(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let m = member(&s, &h, false, true).await?;
    let rows = ai::list_skills(s.db.pool(), &m.team_id, &m.id, Some(&id), false).await?;
    Ok(ok(json!({"skills":rows})))
}

async fn change(s: AppState, h: HeaderMap, req: ai::Grant, revoke: bool) -> ApiResult<Value> {
    let m = member(&s, &h, true, true).await?;
    if !valid_id(&req.member_id, 36)
        || !valid_id(&req.skill_id, 80)
        || (!revoke && (!valid_id(&req.version_id, 36) || req.content_hash.len() != 64))
        || (revoke
            && (!req.version_id.is_empty()
                || !req.content_hash.is_empty()
                || req.expected_revision < 1))
    {
        return Err(AppError::bad_request("技能编号、授权版本或成员无效").into());
    }
    let item = ai::change_skill(s.db.pool(), &m.team_id, &m.id, &req, revoke).await?;
    Ok(ok(match item {
        Some(item) => json!({"skill":item}),
        None => json!({"revoked":true}),
    }))
}

async fn validate_request(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, crate::ApiError> {
    let mut req = req;
    if req.method() == axum::http::Method::POST {
        let path = req.uri().path();
        let no_input = path.contains("/text-generation/task/");
        let limit = if path.contains("/model/") || path.ends_with("/tools") {
            8 * 1024 * 1024 + 16 * 1024
        } else {
            64 * 1024
        };
        let (head, body) = req.into_parts();
        let raw = axum::body::to_bytes(body, limit)
            .await
            .map_err(|_| AppError::new(413, "请求内容超出上限"))?;
        if !(no_input && raw.is_empty()) && !crate::routes_team_projects::validate_json_keys(&raw) {
            return Err(AppError::bad_request("请求内容无效或包含重复字段").into());
        }
        req = axum::extract::Request::from_parts(head, axum::body::Body::from(raw));
    }
    let mut response = next.run(req).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .merge(generation::routes())
        .nest(
            "/team/assistant",
            tools::routes()
                .merge(model::routes())
                .merge(assistant::routes()),
        )
        .route("/team/skills/catalog", get(catalog))
        .route("/team/skills/candidates", get(candidates))
        .route("/team/skills/members/{id}", get(grants))
        .route(
            "/team/skills/grants",
            post(|State(s), h, Json(req)| change(s, h, req, false)),
        )
        .route(
            "/team/skills/grants/revoke",
            post(|State(s), h, Json(req)| change(s, h, req, true)),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            8 * 1024 * 1024 + 16 * 1024,
        ))
        .map_router(|router| router.route_layer(axum::middleware::from_fn(validate_request)))
}
