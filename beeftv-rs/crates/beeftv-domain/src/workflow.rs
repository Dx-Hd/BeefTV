//! 画布可复用工作流领域服务（模板、不可变版本与运行实例派发，1:1 对齐 Go `canvas_workflows*`）。

use beeftv_core::AppError;
use beeftv_db::{
    models::{CanvasWorkflowRevisionRow, CanvasWorkflowRow, CanvasWorkflowRunRow},
    repo::{self, CreateTaskInput},
    Database,
};
use beeftv_tasks::worker::TaskWorkerHandle;
use serde_json::{json, Value};
use uuid::Uuid;

pub struct WorkflowService;

impl WorkflowService {
    pub async fn list(
        db: &Database,
        user_id: &str,
        limit: i64,
    ) -> Result<Vec<CanvasWorkflowRow>, AppError> {
        repo::list_workflows(db.pool(), user_id, limit)
            .await
            .map_err(AppError::internal)
    }

    pub async fn create(
        db: &Database,
        user_id: &str,
        name: String,
        description: String,
    ) -> Result<CanvasWorkflowRow, AppError> {
        if name.trim().is_empty() {
            return Err(AppError::bad_request("工作流名称不能为空"));
        }
        repo::create_workflow(db.pool(), user_id, name.trim().to_string(), description)
            .await
            .map_err(AppError::internal)
    }

    pub async fn publish_version(
        db: &Database,
        user_id: &str,
        workflow_id: &str,
        definition_json: String,
        description_override: Option<String>,
    ) -> Result<CanvasWorkflowRevisionRow, AppError> {
        let _: Value = serde_json::from_str(&definition_json)
            .map_err(|_| AppError::bad_request("工作流 definitionJson 必须是合法 JSON"))?;

        repo::publish_workflow_version(
            db.pool(),
            user_id,
            workflow_id,
            definition_json,
            description_override,
        )
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("工作流不存在"))
    }

    pub async fn list_versions(
        db: &Database,
        user_id: &str,
        workflow_id: &str,
    ) -> Result<Vec<CanvasWorkflowRevisionRow>, AppError> {
        let _wf = repo::get_workflow(db.pool(), user_id, workflow_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("工作流不存在"))?;
        repo::list_workflow_versions(db.pool(), user_id, workflow_id)
            .await
            .map_err(AppError::internal)
    }

    pub async fn list_runs(
        db: &Database,
        user_id: &str,
        workflow_id: &str,
    ) -> Result<Vec<CanvasWorkflowRunRow>, AppError> {
        repo::list_workflow_runs(db.pool(), user_id, workflow_id)
            .await
            .map_err(AppError::internal)
    }

    pub async fn trigger_run(
        db: &Database,
        worker: Option<&TaskWorkerHandle>,
        user_id: &str,
        workflow_id: &str,
        input_json: String,
    ) -> Result<CanvasWorkflowRunRow, AppError> {
        let wf = repo::get_workflow(db.pool(), user_id, workflow_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::not_found("工作流不存在"))?;

        let versions = repo::list_workflow_versions(db.pool(), user_id, workflow_id)
            .await
            .map_err(AppError::internal)?;
        let latest = versions
            .first()
            .ok_or_else(|| AppError::bad_request("工作流尚未发布任何版本，无法运行"))?;

        let run = repo::create_workflow_run(
            db.pool(),
            user_id,
            workflow_id,
            wf.revision.max(latest.revision),
            wf.name.clone(),
            latest.definition_json.clone(),
            input_json.clone(),
        )
        .await
        .map_err(AppError::internal)?;

        let graph: Value = serde_json::from_str(&latest.definition_json).unwrap_or(Value::Null);
        let steps = graph
            .get("steps")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut dispatched_task_ids = Vec::new();
        for (idx, step) in steps.iter().enumerate() {
            let task_type = step
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("text")
                .to_string();
            let prompt = step
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let provider = step
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or("mock")
                .to_string();
            let model = step
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let op_id = format!("wfrun-{}-{idx}-{}", run.id, Uuid::new_v4());
            let task = repo::create_task(
                db.pool(),
                user_id,
                CreateTaskInput {
                    project_id: workflow_id.to_string(),
                    client_operation_id: Some(op_id),
                    task_type,
                    prompt,
                    operation: format!("workflow_step_{idx}"),
                    provider,
                    model,
                    input_json: input_json.clone(),
                },
            )
            .await
            .map_err(AppError::internal)?;
            dispatched_task_ids.push(task.id);
        }

        if let Some(w) = worker
            && !dispatched_task_ids.is_empty()
        {
            w.notify();
        }

        let state_json = json!({
            "dispatchedTaskIds": dispatched_task_ids,
            "stepCount": steps.len(),
        })
        .to_string();
        let _ = repo::finish_workflow_run(db.pool(), &run.id, "dispatched", &state_json).await;

        let mut finished = run;
        finished.status = "dispatched".to_string();
        finished.state_json = state_json;
        Ok(finished)
    }
}
