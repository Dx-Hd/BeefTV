//! 统一业务操作契约层（对应原 `backend/internal/ops`）。
//!
//! 所有 HTTP 接口、内置 Durable Agent 工具与本机 MCP 工具统一复用 `WorkspaceOps`，
//! 彻底杜绝三端各自拼装 SQL 或绕过乐观锁与校验规则。

use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasProjectRow, ProjectRow, SkillRow, TaskRow},
    repo::{self, CreateTaskInput},
    Database, DbError,
};
use beeftv_domain::{workflow::WorkflowService, SkillService};
use beeftv_tasks::worker::TaskWorkerHandle;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub mod catalog;
pub mod canvas;
pub use catalog::ensure_owner_token;

/// 画布只读摘要视图（供 Agent 与 MCP 快速理解画布结构而无需吞入巨型原始 JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasSummaryView {
    pub id: String,
    pub title: String,
    pub revision: i64,
    pub node_count: usize,
    pub nodes: Vec<CanvasNodeBrief>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasNodeBrief {
    pub id: String,
    pub node_type: String,
    pub label: String,
    pub task_status: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub content_excerpt: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub size: String,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}…")
}

#[derive(Clone)]
pub struct WorkspaceOps {
    db: Database,
    workspace_id: String,
    worker: Option<TaskWorkerHandle>,
}

impl WorkspaceOps {
    pub fn new(db: Database, workspace_id: String, worker: Option<TaskWorkerHandle>) -> Self {
        Self {
            db,
            workspace_id,
            worker,
        }
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub async fn list_projects(&self, limit: i64) -> Result<Vec<ProjectRow>, AppError> {
        repo::list_projects(self.db.pool(), &self.workspace_id, limit)
            .await
            .map_err(AppError::internal)
    }

    pub async fn list_canvases(&self, limit: i64) -> Result<Vec<CanvasProjectRow>, AppError> {
        repo::list_canvas_projects(self.db.pool(), &self.workspace_id, limit)
            .await
            .map_err(AppError::internal)
    }

    pub async fn get_canvas_summary(&self, canvas_id: &str) -> Result<CanvasSummaryView, AppError> {
        let canvas = repo::get_canvas_project(self.db.pool(), &self.workspace_id, canvas_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;

        let parsed: Value = serde_json::from_str(&canvas.payload_json).unwrap_or(Value::Null);
        let raw_nodes = parsed
            .get("nodes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let nodes = raw_nodes
            .iter()
            .map(|n| {
                let meta = n.get("metadata");
                let data = n.get("data");
                let node_type = n
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let label = n
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| meta.and_then(|m| m.get("workflowTitle")).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()))
                    .or_else(|| data.and_then(|d| d.get("label").or_else(|| d.get("title"))).and_then(|v| v.as_str()))
                    .unwrap_or_default()
                    .to_string();
                let task_status = meta
                    .and_then(|m| m.get("taskStatus").or_else(|| m.get("status")))
                    .or_else(|| data.and_then(|d| d.get("taskStatus")))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let prompt = meta
                    .and_then(|m| m.get("prompt"))
                    .and_then(|v| v.as_str())
                    .map(|s| truncate_chars(s, 240))
                    .unwrap_or_default();
                let content_excerpt = if matches!(node_type.as_str(), "text" | "script" | "markdown") {
                    meta.and_then(|m| m.get("content"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim_start().starts_with("data:"))
                        .map(|s| truncate_chars(s, 320))
                        .unwrap_or_default()
                } else {
                    meta.and_then(|m| m.get("storageKey"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| format!("[media:{s}]"))
                        .unwrap_or_default()
                };
                let model = meta
                    .and_then(|m| m.get("model"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let size = meta
                    .and_then(|m| m.get("size"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                CanvasNodeBrief {
                    id: n.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                    node_type,
                    label,
                    task_status,
                    prompt,
                    content_excerpt,
                    model,
                    size,
                }
            })
            .collect::<Vec<_>>();

        Ok(CanvasSummaryView {
            id: canvas.id,
            title: canvas.title,
            revision: canvas.revision,
            node_count: nodes.len(),
            nodes,
        })
    }

    pub async fn get_canvas_raw_json(&self, canvas_id: &str) -> Result<CanvasProjectRow, AppError> {
        repo::get_canvas_project(self.db.pool(), &self.workspace_id, canvas_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))
    }

    /// 向画布安全追加或合并一个节点（经乐观锁 `expected_revision` 校验）。
    pub async fn apply_canvas_node_patch(
        &self,
        canvas_id: &str,
        node: Value,
    ) -> Result<CanvasProjectRow, AppError> {
        let canvas = repo::get_canvas_project(self.db.pool(), &self.workspace_id, canvas_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;

        let mut root: Value =
            serde_json::from_str(&canvas.payload_json).unwrap_or_else(|_| json!({ "nodes": [] }));
        let nodes = root
            .as_object_mut()
            .ok_or_else(|| AppError::bad_request("画布 JSON 顶层必须是对象"))?
            .entry("nodes")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| AppError::bad_request("画布 nodes 必须是数组"))?;

        let target_id = node
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        if !target_id.is_empty()
            && let Some(existing) = nodes
                .iter_mut()
                .find(|n| n.get("id").and_then(|v| v.as_str()) == Some(target_id.as_str()))
        {
            *existing = node;
        } else {
            nodes.push(node);
        }

        let new_payload = serde_json::to_string(&root).map_err(AppError::internal)?;
        tracing::info!(canvas_id = %canvas_id, revision = canvas.revision, "applying canvas node patch");

        match repo::update_canvas_project(
            self.db.pool(),
            &self.workspace_id,
            canvas_id,
            None,
            Some(new_payload),
            Some(canvas.revision),
        )
        .await
        {
            Ok(Some(updated)) => Ok(updated),
            Ok(None) => Err(AppError::not_found("画布工程不存在")),
            Err(DbError::RevisionConflict { expected, actual }) => Err(AppError::conflict(
                format!("画布版本冲突（期望 {expected}，实际 {actual}）"),
            )),
            Err(e) => Err(AppError::internal(e)),
        }
    }

    pub async fn create_task(&self, input: CreateTaskInput) -> Result<TaskRow, AppError> {
        if matches!(
            input.task_type.as_str(),
            "cloud_agent" | "cloud_agent_step" | "agent_memory_compact"
        ) {
            return Err(AppError::bad_request("旧版内置 Agent 任务类型已停用"));
        }
        let task = repo::create_task(self.db.pool(), &self.workspace_id, input)
            .await
            .map_err(AppError::internal)?;
        if let Some(w) = &self.worker {
            w.notify();
        }
        Ok(task)
    }

    pub async fn get_task(&self, task_id: &str) -> Result<TaskRow, AppError> {
        repo::get_task(self.db.pool(), &self.workspace_id, task_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("任务不存在"))
    }

    pub async fn list_skills(&self) -> Result<Vec<SkillRow>, AppError> {
        SkillService::list(&self.db, &self.workspace_id).await
    }

    pub async fn list_assets(
        &self,
        limit: i64,
    ) -> Result<Vec<beeftv_db::models::AssetRow>, AppError> {
        repo::list_assets(self.db.pool(), &self.workspace_id, limit)
            .await
            .map_err(AppError::internal)
    }

    pub async fn list_tasks(&self, limit: i64) -> Result<Vec<TaskRow>, AppError> {
        repo::list_tasks(self.db.pool(), &self.workspace_id, None, false, limit)
            .await
            .map_err(AppError::internal)
    }

    pub async fn update_canvas_node(
        &self,
        canvas_id: &str,
        node_id: &str,
        patch: Value,
    ) -> Result<CanvasProjectRow, AppError> {
        let patch_obj = patch
            .as_object()
            .ok_or_else(|| AppError::bad_request("节点 patch 必须是对象"))?;
        let canvas = repo::get_canvas_project(self.db.pool(), &self.workspace_id, canvas_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
        let mut root: Value =
            serde_json::from_str(&canvas.payload_json).unwrap_or_else(|_| json!({ "nodes": [] }));
        let nodes = root
            .get_mut("nodes")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| AppError::not_found("画布节点不存在"))?;
        let target = nodes
            .iter_mut()
            .find(|n| n.get("id").and_then(Value::as_str) == Some(node_id))
            .ok_or_else(|| AppError::not_found(format!("画布节点不存在: {node_id}")))?;
        if let Value::Object(map) = target {
            for (k, v) in patch_obj {
                if k != "id" {
                    map.insert(k.clone(), v.clone());
                }
            }
        }
        let new_payload = serde_json::to_string(&root).map_err(AppError::internal)?;
        match repo::update_canvas_project(
            self.db.pool(),
            &self.workspace_id,
            canvas_id,
            None,
            Some(new_payload),
            Some(canvas.revision),
        )
        .await
        {
            Ok(Some(updated)) => Ok(updated),
            Ok(None) => Err(AppError::not_found("画布工程不存在")),
            Err(DbError::RevisionConflict { expected, actual }) => Err(AppError::conflict(
                format!("画布版本冲突（期望 {expected}，实际 {actual}）"),
            )),
            Err(e) => Err(AppError::internal(e)),
        }
    }

    pub async fn delete_canvas_node(
        &self,
        canvas_id: &str,
        node_id: &str,
    ) -> Result<CanvasProjectRow, AppError> {
        let canvas = repo::get_canvas_project(self.db.pool(), &self.workspace_id, canvas_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("画布工程不存在"))?;
        let mut root: Value =
            serde_json::from_str(&canvas.payload_json).unwrap_or_else(|_| json!({ "nodes": [] }));
        let mut removed = false;
        if let Some(nodes) = root.get_mut("nodes").and_then(Value::as_array_mut) {
            let before = nodes.len();
            nodes.retain(|n| n.get("id").and_then(Value::as_str) != Some(node_id));
            removed = nodes.len() < before;
        }
        if !removed {
            return Err(AppError::not_found(format!("画布节点不存在: {node_id}")));
        }
        if let Some(conns) = root.get_mut("connections").and_then(Value::as_array_mut) {
            conns.retain(|c| {
                c.get("from").and_then(Value::as_str) != Some(node_id)
                    && c.get("to").and_then(Value::as_str) != Some(node_id)
                    && c.get("source").and_then(Value::as_str) != Some(node_id)
                    && c.get("target").and_then(Value::as_str) != Some(node_id)
            });
        }
        let new_payload = serde_json::to_string(&root).map_err(AppError::internal)?;
        match repo::update_canvas_project(
            self.db.pool(),
            &self.workspace_id,
            canvas_id,
            None,
            Some(new_payload),
            Some(canvas.revision),
        )
        .await
        {
            Ok(Some(updated)) => Ok(updated),
            Ok(None) => Err(AppError::not_found("画布工程不存在")),
            Err(DbError::RevisionConflict { expected, actual }) => Err(AppError::conflict(
                format!("画布版本冲突（期望 {expected}，实际 {actual}）"),
            )),
            Err(e) => Err(AppError::internal(e)),
        }
    }

    pub async fn list_workflows(&self, limit: i64) -> Result<Value, AppError> {
        let items = WorkflowService::list(&self.db, &self.workspace_id, limit).await?;
        serde_json::to_value(items).map_err(AppError::internal)
    }
}
