use crate::DbError;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CanvasQuery {
    page: Option<i64>,
    page_size: Option<i64>,
    project_id: String,
    q: String,
    sort: String,
}

#[derive(sqlx::FromRow)]
struct Summary {
    id: String,
    project_id: String,
    folder_id: String,
    title: String,
    revision: i64,
    created_at: String,
    updated_at: String,
}

fn preview(node: &Value) -> Option<Value> {
    if !matches!(node["type"].as_str(), Some("image" | "video")) {
        return None;
    }
    let original = &node["metadata"];
    let mut metadata = json!({});
    if let Some(key) = original["storageKey"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.contains(['?', '#', '@']))
    {
        metadata["storageKey"] = json!(key);
    }
    let safe_url = |s: &&str| {
        s.len() <= 2048
            && !s.contains(['?', '#', '@'])
            && ["https://", "http://", "/api/", "/resources/"]
                .iter()
                .any(|p| s.starts_with(p))
    };
    for key in ["previewContent", "content"] {
        if let Some(url) = original[key].as_str().filter(safe_url) {
            metadata[key] = json!(url);
        }
    }
    if let Some(url) = original["videoPreview"]["content"].as_str().filter(safe_url) {
        metadata["videoPreview"] = json!({"content":url});
    }
    if metadata.as_object()?.is_empty() {
        return None;
    }
    let mut item = json!({"position":{"x":0,"y":0},"metadata":metadata});
    for key in ["id", "type", "title"] {
        if let Some(s) = node[key].as_str() {
            item[key] = json!(s.chars().take(256).collect::<String>())
        }
    }
    for key in ["width", "height"] {
        if node[key].is_number() {
            item[key] = node[key].clone()
        }
    }
    Some(item)
}

pub async fn page(pool: &SqlitePool, user: &str, query: &CanvasQuery) -> Result<Value, DbError> {
    let paged = query.page.is_some()
        || query.page_size.is_some()
        || !query.project_id.is_empty()
        || !query.q.is_empty()
        || !query.sort.is_empty();
    let page = query.page.unwrap_or(1).max(1);
    if page > 1_000_000 {
        return Err(DbError::Invalid("页码超出范围".into()));
    }
    let size = query.page_size.filter(|n| *n > 0).unwrap_or(40).min(50);
    let project = query.project_id.trim();
    let where_sql = match project {
        "" | "all" => "user_id=?1",
        "independent" => "user_id=?1 AND coalesce(project_id,'')=''",
        _ => "user_id=?1 AND project_id=?2",
    };
    let search = query.q.trim().to_lowercase();
    let filter = format!("{where_sql} AND (?3='' OR lower(title) LIKE '%' || ?3 || '%')");
    let order = match query.sort.as_str() {
        "name" => "title,id",
        "nodes" => "coalesce(json_array_length(payload_json,'$.nodes'),0) DESC,id",
        _ => "updated_at DESC,id",
    };
    let mut tx = pool.begin().await?;
    let total: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM canvas_projects WHERE {filter}"))
        .bind(user)
        .bind(project)
        .bind(&search)
        .fetch_one(&mut *tx)
        .await?;
    let rows=sqlx::query_as::<_,Summary>(&format!(
        "SELECT id,coalesce(project_id,'') project_id,coalesce(library_folder_id,'') folder_id,
         coalesce(title,'') title,revision,CAST(created_at AS TEXT) created_at,CAST(updated_at AS TEXT) updated_at
         FROM canvas_projects WHERE {filter} ORDER BY {order} LIMIT ?4 OFFSET ?5"
    )).bind(user).bind(project).bind(search).bind(if paged {size}else{-1}).bind((page-1)*size)
      .fetch_all(&mut *tx).await?;
    let mut projects = Vec::with_capacity(rows.len());
    for row in rows {
        let mut item = json!({"id":row.id,"title":row.title,"revision":row.revision,
            "createdAt":row.created_at,"updatedAt":row.updated_at});
        if !row.project_id.is_empty() {
            item["projectId"] = json!(row.project_id);
            item["workspaceProjectId"] = json!(row.project_id);
        }
        if !row.folder_id.is_empty() {
            item["folderId"] = json!(row.folder_id);
        }
        // Decode just one page member at a time. Large inline media must not accumulate in memory.
        if paged {
            let raw:String=sqlx::query_scalar("SELECT coalesce(json_extract(payload_json,'$.nodes'),'[]') FROM canvas_projects WHERE id=? AND user_id=?")
                .bind(row.id).bind(user).fetch_one(&mut *tx).await?;
            let nodes = serde_json::from_str::<Vec<Value>>(&raw)
                .map_err(|_| DbError::Invalid("画布节点格式无效".into()))?;
            item["nodeCount"] = json!(nodes.len());
            item["previewNodes"] = Value::Array(nodes.iter().filter_map(preview).collect());
        }
        projects.push(item);
    }
    tx.commit().await?;
    Ok(
        json!({"projects":projects,"page":page,"pageSize":if paged {size}else{total},"total":total,
        "hasMore":paged && page*size<total}),
    )
}
