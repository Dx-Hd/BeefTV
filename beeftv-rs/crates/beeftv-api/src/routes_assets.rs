//! 工作区素材库接口。分页读取完整素材，未分页时仅返回同步所需的摘要。
use crate::{ApiResult, AppState, default_empty_json, ok};
use axum::{
    Json,
    extract::{Path, Query, State},
    routing::{get, patch, post},
};
use beeftv_core::AppError;
use beeftv_db::{
    models::AssetRow,
    repo,
    repo_assets::{self, Filter},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAssetRequest {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    title: String,
    #[serde(default = "default_empty_json")]
    payload_json: String,
    #[serde(default)]
    folder_id: String,
}

pub(crate) fn asset_row_to_view(row: &AssetRow) -> Value {
    let mut obj = serde_json::from_str::<serde_json::Map<String, Value>>(&row.payload_json)
        .unwrap_or_default();
    for (field, v) in [
        ("id", &row.id),
        ("userId", &row.user_id),
        ("kind", &row.kind),
        ("category", &row.category),
        ("status", &row.status),
        ("title", &row.title),
        ("createdAt", &row.created_at),
        ("updatedAt", &row.updated_at),
    ] {
        obj.insert(field.into(), json!(v));
    }
    // 文件夹及主版本独立更新，历史正文可能仍含旧值。
    for (field, v) in [
        ("folderId", &row.folder_id),
        ("primaryVersionId", &row.primary_version_id),
    ] {
        if v.is_empty() {
            obj.remove(field);
        } else {
            obj.insert(field.into(), json!(v));
        }
    }
    obj.entry("tags").or_insert_with(|| json!([]));
    if !obj.contains_key("coverUrl") {
        let data = obj.get("data").unwrap_or(&Value::Null);
        let url = ["dataUrl", "url"]
            .iter()
            .find_map(|key| data[*key].as_str().filter(|s| !s.trim().is_empty()))
            .map(str::to_string)
            .or_else(|| {
                data["storageKey"]
                    .as_str()
                    .and_then(|v| v.trim().strip_prefix("resource:"))
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(|id| format!("/api/resources/{id}/file"))
            })
            .unwrap_or_default();
        obj.insert("coverUrl".into(), json!(url));
    }
    if matches!(row.kind.as_str(), "image" | "video")
        && let Some(data) = obj.get_mut("data").and_then(Value::as_object_mut)
    {
        for key in ["width", "height"] {
            if data
                .get(key)
                .and_then(Value::as_f64)
                .is_none_or(|n| n <= 0.0)
            {
                data.insert(key.into(), json!(1));
            }
        }
    }
    Value::Object(obj)
}

#[derive(Debug, Deserialize)]
struct BatchAssetIdsRequest {
    #[serde(default)]
    ids: Vec<String>,
}

async fn list_assets(
    State(state): State<AppState>,
    Query(params): Query<BTreeMap<String, String>>,
) -> ApiResult<Value> {
    if !params.keys().any(|k| {
        matches!(
            k.as_str(),
            "page"
                | "pageSize"
                | "kind"
                | "category"
                | "folderId"
                | "uncategorized"
                | "status"
                | "q"
                | "favorite"
                | "recent"
                | "project"
                | "projectId"
                | "generated"
        )
    }) {
        return Ok(ok(repo_assets::summaries(
            state.db.pool(),
            &state.workspace_id,
        )
        .await?));
    }
    let field = |k: &str| params.get(k).cloned().unwrap_or_default();
    let flag = |k: &str| {
        params
            .get(k)
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
    };
    let number = |k: &str, default: i64| match params.get(k).map(|s| s.trim()) {
        None | Some("") => Ok(default),
        Some(v) => v
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| AppError::bad_request("页码和每页数量必须是正整数")),
    };
    let q = Filter {
        page: number("page", 1)?,
        page_size: number("pageSize", 40)?,
        kind: field("kind"),
        category: field("category"),
        folder_id: if flag("uncategorized") {
            Some(String::new())
        } else {
            params.get("folderId").cloned()
        },
        query: field("q"),
        status: field("status"),
        favorite: flag("favorite"),
        recent: flag("recent"),
        project: field("project"),
        project_id: field("projectId"),
        generated: flag("generated"),
    };
    let result = repo_assets::page(state.db.pool(), &state.workspace_id, &q).await?;
    let mut data = match result.facets {
        Some(facets) => json!(facets),
        None => json!({}),
    };
    data["page"] = json!(result.page);
    data["pageSize"] = json!(result.page_size);
    data["total"] = json!(result.total);
    data["hasMore"] = json!(result.has_more);
    data["assets"] = Value::Array(result.items.iter().map(asset_row_to_view).collect());
    Ok(ok(data))
}

async fn lookup_assets_batch(
    State(state): State<AppState>,
    Json(req): Json<BatchAssetIdsRequest>,
) -> ApiResult<Value> {
    let items = repo_assets::batch(state.db.pool(), &state.workspace_id, &req.ids).await?;
    let assets: Vec<_> = items.iter().map(asset_row_to_view).collect();
    Ok(ok(json!({"assets":assets})))
}

async fn get_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<serde_json::Value> {
    let item = repo::get_asset(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("素材不存在"))?;
    Ok(ok(serde_json::json!({ "asset": asset_row_to_view(&item) })))
}

async fn put_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> ApiResult<serde_json::Value> {
    let asset_val = body.get("asset").cloned().unwrap_or(body);
    let mut obj = asset_val
        .as_object()
        .cloned()
        .ok_or_else(|| AppError::bad_request("素材数据格式无效"))?;
    if obj.get("id").is_some_and(|v| v != &id) {
        return Err(AppError::bad_request("素材 ID 与请求路径不匹配").into());
    }
    obj.insert("id".to_string(), serde_json::json!(id));
    let kind = obj
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("image")
        .to_string();
    let category = obj
        .get("category")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("other")
        .to_string();
    let status = obj
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("confirmed")
        .to_string();
    let title = obj
        .get("title")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let folder_id = obj
        .get("folderId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let primary_version_id = obj
        .get("primaryVersionId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let payload_json =
        serde_json::to_string(&serde_json::Value::Object(obj)).map_err(AppError::internal)?;
    let row = repo::upsert_asset(
        state.db.pool(),
        &state.workspace_id,
        &id,
        kind,
        category,
        status,
        title,
        folder_id,
        primary_version_id,
        payload_json,
    )
    .await?;
    Ok(ok(serde_json::json!({ "asset": asset_row_to_view(&row) })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveAssetsFolderRequest {
    #[serde(default)]
    asset_ids: Vec<String>,
    #[serde(default)]
    folder_id: String,
}

async fn move_assets_folder(
    State(state): State<AppState>,
    Json(req): Json<MoveAssetsFolderRequest>,
) -> ApiResult<serde_json::Value> {
    let folder = req.folder_id.trim();
    let moved =
        repo::move_assets_folder(state.db.pool(), &state.workspace_id, &req.asset_ids, folder)
            .await?;
    Ok(ok(json!({ "assetIds": moved, "folderId": folder })))
}

async fn create_asset(
    State(state): State<AppState>,
    Json(req): Json<CreateAssetRequest>,
) -> ApiResult<AssetRow> {
    let item = repo::upsert_asset(
        state.db.pool(),
        &state.workspace_id,
        &uuid::Uuid::new_v4().to_string(),
        req.kind,
        req.category,
        "draft".into(),
        req.title,
        req.folder_id,
        String::new(),
        req.payload_json,
    )
    .await?;
    Ok(ok(item))
}

async fn delete_asset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<BTreeMap<String, String>>,
) -> ApiResult<Value> {
    let expected = params
        .get("expectedStatus")
        .map(|v| v.trim())
        .unwrap_or_default();
    if !matches!(expected, "" | "archived") {
        return Err(AppError::bad_request("删除条件无效").into());
    }
    let existing = repo::get_asset(state.db.pool(), &state.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("素材不存在"))?;
    if !expected.is_empty() && existing.status != expected {
        return Err(AppError::conflict("素材状态已变化，请刷新后重新核对").into());
    }

    let refs = repo::find_asset_references(state.db.pool(), &state.workspace_id, &id).await?;
    if !refs.is_empty() {
        let mut details = BTreeMap::new();
        details.insert(
            "references".to_string(),
            serde_json::to_value(&refs).unwrap_or_default(),
        );
        return Err(AppError::conflict("素材仍被引用，无法删除")
            .with_details(details)
            .into());
    }

    repo_assets::delete_if_unchanged(state.db.pool(), &existing).await?;
    Ok(ok(json!({"id":id,"deleted":true})))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/assets", get(list_assets).post(create_asset))
        .route("/assets/batch", post(lookup_assets_batch))
        .route("/assets/folder", patch(move_assets_folder))
        .route(
            "/assets/{id}",
            get(get_asset).put(put_asset).delete(delete_asset),
        )
}
