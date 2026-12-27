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
    workspace_project_id: String,
    folder_id: String,
    group_by: String,
    q: String,
    sort: String,
}

#[derive(sqlx::FromRow)]
struct Summary {
    id: String,
    project_id: String,
    group_id: String,
    canvas_title: String,
    folder_id: String,
    title: String,
    revision: i64,
    node_count: i64,
    canvas_count: i64,
    media: String,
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
    if let Some(url) = original["videoPreview"]["content"]
        .as_str()
        .filter(safe_url)
    {
        metadata["videoPreview"] = json!({"content":url});
    }
    if let Some(key) = original["videoPreview"]["storageKey"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.contains(['?', '#', '@']))
    {
        metadata["videoPreview"]["storageKey"] = json!(key);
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

const MEMBER_KEY: &str = "c.group_id";

impl CanvasQuery {
    fn paged(&self) -> bool {
        self.page.is_some()
            || self.page_size.is_some()
            || [
                &self.project_id,
                &self.workspace_project_id,
                &self.folder_id,
                &self.group_by,
                &self.q,
                &self.sort,
            ]
            .iter()
            .any(|v| !v.is_empty())
    }
    fn statements(&self) -> Result<(String, String), DbError> {
        let mut filter = match self.project_id.trim() {
            "" | "all" => "c.user_id=?1",
            "independent" => "c.user_id=?1 AND c.project_id=''",
            _ => "c.user_id=?1 AND c.project_id=?2",
        }
        .to_owned();
        if !self.workspace_project_id.trim().is_empty() {
            filter.push_str(&format!(" AND {MEMBER_KEY}=?3"))
        }
        let order = match self.sort.as_str() {
            "name" => "title,id",
            "nodes" => "node_count DESC,id",
            _ if self.group_by.is_empty() && !self.workspace_project_id.trim().is_empty() => {
                "c.canvas_id=?3 DESC,c.created_at,c.canvas_id"
            }
            _ => "updated_at DESC,id",
        };
        let folder = " AND (?5 IS NULL OR folder_id=?5)";
        let source = "FROM rs_canvas_summaries c";
        let fields = "c.canvas_id id,c.project_id,c.group_id,c.canvas_title,c.folder_id,c.title,c.revision,c.created_at";
        // Numbered slots keep the same bindings in both queries. Only search or
        // filter when requested so the normal recent / name indexes still apply.
        let (base, count, rows) = match self.group_by.trim() {
            "" => {
                if !self.q.trim().is_empty() {
                    filter.push_str(" AND (instr(lower(c.title),?4)>0 OR instr(lower(c.canvas_title),?4)>0)")
                }
                filter.push_str(folder);
                let count = format!("SELECT count(*) FROM rs_canvas_summaries c WHERE {filter}");
                let rows = format!(
                    "SELECT {fields},c.updated_at,c.node_count,1 canvas_count,c.media
                    {source} WHERE {filter} ORDER BY {order} LIMIT ?6 OFFSET ?7"
                );
                (String::new(), count, rows)
            }
            "workspace" => {
                let base=format!("WITH members AS (
                    SELECT {fields},{MEMBER_KEY} gid,
                    row_number() OVER (PARTITION BY {MEMBER_KEY} ORDER BY c.canvas_id={MEMBER_KEY} DESC,c.created_at,c.canvas_id) pos,
                    max(c.updated_at) OVER grp updated_at, count(*) OVER grp canvas_count,
                    sum(c.node_count) OVER grp node_count, max(max(instr(lower(c.title),?4),instr(lower(c.canvas_title),?4))) OVER grp hit
                    {source} WHERE {filter} WINDOW grp AS (PARTITION BY {MEMBER_KEY})
                ), roots AS (SELECT * FROM members WHERE pos=1 AND (?4='' OR hit>0) {folder})");
                let count = "SELECT count(*) FROM roots".to_owned();
                // Apply the limit before fetching media. A correlated preview in a
                // sorted SELECT would otherwise run for every possible page candidate.
                let rows=format!(", picked AS MATERIALIZED (SELECT * FROM roots ORDER BY {order} LIMIT ?6 OFFSET ?7)
                    SELECT roots.*,CASE WHEN roots.canvas_count=1 THEN
                       (SELECT media FROM rs_canvas_summaries WHERE user_id=?1 AND canvas_id=roots.id)
                    ELSE (SELECT json_group_array(json(item)) FROM (
                      SELECT j.value item FROM rs_canvas_summaries g JOIN json_each(g.media) j
                      WHERE g.user_id=?1 AND g.group_id=roots.gid
                      ORDER BY g.canvas_id=g.group_id DESC,g.created_at,g.canvas_id,j.key LIMIT 4
                    )) END media FROM picked roots ORDER BY {order}");
                (base, count, rows)
            }
            _ => return Err(DbError::Invalid("未知的画布分组方式".into())),
        };
        Ok((format!("{base} {count}"), format!("{base} {rows}")))
    }
}

pub async fn page(pool: &SqlitePool, user: &str, query: &CanvasQuery) -> Result<Value, DbError> {
    let paged = query.paged();
    let page = query.page.unwrap_or(1).max(1);
    if page > 1_000_000 {
        return Err(DbError::Invalid("页码超出范围".into()));
    }
    let size = query.page_size.filter(|v| *v > 0).unwrap_or(40).min(50);
    let search = query.q.trim().to_lowercase();
    let folder = match query.folder_id.trim() {
        "" => None,
        "root" => Some(""),
        id => Some(id),
    };
    let (count_sql, rows_sql) = query.statements()?;
    let mut tx = pool.begin().await?;
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(user)
        .bind(query.project_id.trim())
        .bind(query.workspace_project_id.trim())
        .bind(&search)
        .bind(folder)
        .fetch_one(&mut *tx)
        .await?;
    let rows = sqlx::query_as::<_, Summary>(&rows_sql)
        .bind(user)
        .bind(query.project_id.trim())
        .bind(query.workspace_project_id.trim())
        .bind(search)
        .bind(folder)
        .bind(if paged { size } else { -1 })
        .bind((page - 1) * size)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut projects = Vec::with_capacity(rows.len());
    for row in rows {
        let mut item = json!({"id":row.id,"title":row.title,"revision":row.revision,
            "createdAt":row.created_at,"updatedAt":row.updated_at});
        if !row.project_id.is_empty() {
            item["projectId"] = json!(row.project_id);
        }
        if row.group_id != row.id || !row.project_id.is_empty() {
            item["workspaceProjectId"] = json!(row.group_id);
        }
        if !row.canvas_title.is_empty() {
            item["canvasTitle"] = json!(row.canvas_title);
        }
        if !row.folder_id.is_empty() {
            item["folderId"] = json!(row.folder_id);
        }
        if paged {
            let media: Vec<Value> = serde_json::from_str(&row.media)
                .map_err(|_| DbError::Conflict("画布预览数据无效".into()))?;
            item["nodeCount"] = json!(row.node_count);
            item["canvasCount"] = json!(row.canvas_count);
            item["previewNodes"] = Value::Array(media.iter().filter_map(preview).collect());
        }
        projects.push(item);
    }
    Ok(
        json!({"projects":projects,"page":page,"pageSize":if paged {size}else{total},"total":total,"hasMore":paged && page*size<total}),
    )
}
