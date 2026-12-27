use super::*;
use crate::routes_assets::asset_row_to_view;
use beeftv_db::{
    models::{AssetRow, ResourceRow, TaskRow},
    repo_assets, repo_canvas,
};
use std::{collections::BTreeSet, time::Duration};

pub(super) async fn canvas_row(s: &AppState, id: &str) -> Result<CanvasProjectRow> {
    repo::get_canvas_project(s.db.pool(), &s.workspace_id, id)
        .await?
        .ok_or_else(|| AppError::not_found("画布不存在").into())
}

pub(super) fn sanitized(mut data: Value) -> Value {
    fn remove(v: &mut Value) {
        match v {
            Value::Object(obj) => {
                obj.retain(|k, _| {
                    !matches!(
                        k.as_str(),
                        "providerRequestId"
                            | "rawRequest"
                            | "rawResponse"
                            | "localPath"
                            | "filePath"
                            | "apiKeyEncrypted"
                            | "headersEncrypted"
                    )
                });
                for child in obj.values_mut() {
                    remove(child);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(remove),
            Value::String(t)
                if t.starts_with("data:")
                    || t.starts_with("file:")
                    || t.starts_with("blob:")
                    || ((t.starts_with("http://") || t.starts_with("https://"))
                        && t.contains(['?', '@', '#'])) =>
            {
                t.clear()
            }
            _ => {}
        }
    }
    beeftv_core::model_config::hide(&mut data);
    remove(&mut data);
    data
}

pub(super) fn resource_ids(data: &Value) -> BTreeSet<String> {
    fn read(v: &Value, key: &str, ids: &mut BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                for (k, child) in m {
                    read(child, k, ids)
                }
            }
            Value::Array(a) => {
                for child in a {
                    read(child, key, ids)
                }
            }
            Value::String(value) => {
                let id = match key {
                    "resourceId"
                    | "resourceIds"
                    | "previewResourceId"
                    | "referenceResourceId"
                    | "sampleResourceId" => Some(value.as_str()),
                    "storageKey" | "content" | "url" | "imageUrl" | "videoUrl" | "audioUrl"
                    | "previewContent" | "coverUrl" | "dataUrl" => value
                        .strip_prefix("resource:")
                        .or_else(|| value.strip_prefix("/api/resources/")?.split('/').next()),
                    _ => None,
                };
                if let Some(id) = id.filter(|k| !k.is_empty() && !k.contains(['/', '\\', '?', '#'])) {
                    ids.insert(id.into());
                }
            }
            _ => {}
        }
    }
    let mut ids = BTreeSet::new();
    read(data, "", &mut ids);
    ids
}
pub(super) async fn ready(s: &AppState, id: &str) -> Result<ResourceRow> {
    repo::get_resource(s.db.pool(), &s.workspace_id, id)
        .await?
        .filter(|r| r.status == "ready")
        .ok_or_else(|| issue(404, "resource_not_found", "资源不存在、尚未保存或无权访问"))
}
pub(super) async fn asset(s: &AppState, id: &str) -> Result<AssetRow> {
    repo::get_asset(s.db.pool(), &s.workspace_id, id)
        .await?
        .filter(|a| a.status != "archived")
        .ok_or_else(|| issue(404, "asset_not_found", "素材不存在或已归档"))
}

pub(super) async fn asset_binding(s: &AppState, p: &Value) -> Result<Value> {
    let row = asset(s, required(p, "assetId")?).await?;
    let ids = resource_ids(&asset_row_to_view(&row));
    let rid = match text(p, "resourceId") {
        "" if ids.len() == 1 => ids.first().unwrap(),
        "" => return Err(issue(400, "ambiguous_asset_resource", "请选择该素材中的资源")),
        id if ids.contains(id) => id,
        _ => return Err(issue(400, "asset_resource_mismatch", "资源不属于指定素材")),
    };
    let res = ready(s, rid).await?;
    if res.kind != row.kind {
        return Err(issue(400, "node_kind_mismatch", "素材与文件类型不一致"));
    }
    Ok(
        json!({"kind":row.kind,"assetId":row.id,"resourceId":res.id,"storageKey":format!("resource:{rid}"),
        "content":format!("/api/resources/{rid}/file"),"nodeRole":"result","resultOrigin":"library","status":"success",
        "mimeType":res.mime_type,"bytes":res.size,"width":res.width,"height":res.height,"naturalWidth":res.width,
        "naturalHeight":res.height,"durationMs":res.duration_ms}),
    )
}

async fn task(s: &AppState, id: &str) -> Result<TaskRow> {
    repo::get_task(s.db.pool(), &s.workspace_id, id)
        .await?
        .filter(|t| !t.task_type.starts_with("team_"))
        .ok_or_else(|| issue(404, "task_not_found", "任务不存在"))
}

pub(super) async fn check_binding(s: &AppState, p: &Value) -> Result<(TaskRow, Option<beeftv_tasks::canvas_binding::ResolvedBindOutput>)> {
    let row = task(s, required(p, "taskId")?).await?;
    let canvas = canvas_row(s, required(p, "canvasId")?).await?;
    let raw = serde_json::from_str::<Value>(&row.input_json).unwrap_or_default();
    if (!row.project_id.is_empty() && row.project_id != canvas.id && row.project_id != canvas.project_id)
        || (!text(&raw["metadata"], "canvasId").is_empty() && raw["metadata"]["canvasId"] != canvas.id)
    {
        return Err(issue(403, "scope_denied", "任务不属于当前画布或项目"));
    }
    if row.status == "succeeded" {
        let result: Value = serde_json::from_str(&row.result_json).map_err(AppError::internal)?;
        let index = p["outputIndex"].as_u64().unwrap_or(0) as usize;
        let mut output = crate::routes_task_bind::resolve_task_output(&result, &row, index);
        if output.media_type != "text" {
            let resource = ready(s, &output.resource_id).await?;
            if resource.kind != output.media_type {
                return Err(issue(400, "node_kind_mismatch", "任务与文件类型不一致"));
            }
            crate::routes_task_bind::complete_output(&mut output, resource);
        }
        if let Ok(n) = canvas::node(&canvas_row_to_frontend_project(&canvas), text(p, "nodeId"))
            && n["type"] != output.media_type
        {
            return Err(issue(400, "node_kind_mismatch", "任务产物与目标节点类型不匹配"));
        }
        return Ok((row, Some(output)));
    }
    Ok((row,None))
}

pub(super) async fn authorize_assistant(s: &AppState, a: &Actor, op: &str, p: &Value) -> Result<()> {
    if !matches!(
        op,
        "asset.get"
            | "canvas.node.bind_asset"
            | "task.get"
            | "canvas.task.bind"
            | "media.inspect"
            | "media.review"
            | "media.overview"
            | "media.check"
    ) {
        return Ok(());
    }
    let row = canvas_row(s, &a.canvas).await?;
    let doc = canvas_row_to_frontend_project(&row);
    if let Some(id) = p["assetId"].as_str() {
        let item = asset(s, id).await?;
        let in_project = !row.project_id.is_empty()
            && db::linked_asset(s.db.pool(), &s.workspace_id, &row.id, &item.id).await?;
        if !in_project
            && !doc["nodes"]
                .as_array()
                .is_some_and(|nodes| nodes.iter().any(|n| n["metadata"]["assetId"] == id))
        {
            return Err(issue(403, "scope_denied", "该素材不在当前画布及所属项目中"));
        }
    }
    if let Some(id) = p["taskId"].as_str() {
        let t = task(s, id).await?;
        let input: Value = serde_json::from_str(&t.input_json).unwrap_or_default();
        if t.project_id != row.id
            && input["metadata"]["canvasId"] != row.id
            && !doc["nodes"]
                .as_array()
                .is_some_and(|nodes| nodes.iter().any(|n| n["metadata"]["taskId"] == id))
        {
            return Err(issue(403, "scope_denied", "任务不在当前画布中"));
        }
    }
    Ok(())
}

fn task_view(t: &TaskRow) -> Value {
    let result: Value = serde_json::from_str(&t.result_json).unwrap_or_default();
    let mut outputs = result
        .get("outputs")
        .or_else(|| result.get("images"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let outcome = t.disposition().0;
    let media = matches!(
        t.task_type.as_str(),
        "canvas_image" | "canvas_video" | "canvas_audio" | "timeline_render"
    );
    // Timeline renders and single-output audio/video protocols store a named object.
    if media && outputs.is_empty() {
        let output = crate::routes_task_bind::resolve_task_output(&result, t, 0);
        if !output.resource_id.is_empty() {
            outputs.push(json!({"kind":output.media_type,"resourceId":output.resource_id,
                "mimeType":output.mime_type,"durationMs":output.duration_ms}));
        }
    }
    let (state, reason) = match (t.status.as_str(), outcome.phase.as_str()) {
        ("queued" | "held", _) => ("queued", "queued"),
        ("cancelled", _) => ("failed", "cancelled"),
        ("failed", "retrievable") => ("downloading", "result_retrievable"),
        ("failed", "fetching" | "running") => ("saving", "result_pending"),
        ("failed", _) => ("failed", "task_failed"),
        ("succeeded", "failed") => ("failed", "materialization_failed"),
        ("succeeded", "retrievable") => ("downloading", "result_retrievable"),
        ("succeeded", "ready")
            if outputs
                .iter()
                .any(|v| !text(v, "materializationErrorCode").is_empty()) =>
        {
            ("failed", "materialization_failed")
        }
        ("succeeded", "ready")
            if media
                && (outputs.is_empty() || outputs.iter().any(|v| text(v, "resourceId").is_empty())) =>
        {
            ("saving", "saving")
        }
        ("succeeded", "ready") => (
            "completed",
            if outputs.is_empty() { "no_outputs" } else { "saved" },
        ),
        ("succeeded", _) => ("saving", "saving"),
        _ => ("running", "running"),
    };
    sanitized(
        json!({"taskId":t.id,"type":t.task_type,"status":t.status,"progress":t.progress,"outputs":outputs,
        "resultState":result["resultState"].as_str().unwrap_or(&outcome.phase),"delivery":outcome,"outcome":outcome,
        "error":t.error,"errorCode":t.error_code,"reason":reason,
        "createdAt":t.created_at,"updatedAt":t.updated_at,"state":state}),
    )
}

async fn wait(s: &AppState, p: &Value) -> Result<Value> {
    let mut ids = Vec::new();
    let requested = if text(p, "taskId").is_empty() {
        p["taskIds"].as_array().map(Vec::as_slice).unwrap_or_default()
    } else {
        std::slice::from_ref(&p["taskId"])
    };
    for val in requested {
        if let Some(id) = val.as_str().map(str::trim).filter(|id| !id.is_empty())
            && !ids.contains(&id)
        {
            ids.push(id)
        }
    }
    let ms = p["timeoutMs"].as_i64().unwrap_or(25000);
    if !(1..=8).contains(&ids.len()) || ms < 0 {
        return Err(issue(
            400,
            "invalid_params",
            "一次应查询 1 至 8 个任务，超时不得为负数",
        ));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms.min(25000) as u64);
    loop {
        let mut views = Vec::new();
        let mut failed = Vec::new();
        let mut pending = false;
        for id in &ids {
            let value = task(s, id).await?;
            let view = task_view(&value);
            if view["state"] == "failed" {
                failed.push(*id)
            }
            pending |= view["state"] != "failed" && view["state"] != "completed";
            views.push(view)
        }
        if !pending || tokio::time::Instant::now() >= deadline {
            let mut out = json!({"tasks":views,"taskIds":ids,"pending":pending,"timedOut":pending,"cancelled":false,
                "failed":!pending&&!failed.is_empty(),"failedTaskIds":failed,"completed":!pending&&failed.is_empty()});
            if let (Some(canvas), Some(node)) = (p["canvasId"].as_str(), p["nodeId"].as_str()) {
                out["canvasId"] = json!(canvas);
                out["nodeId"] = json!(node);
                match canvas_row(s, canvas).await {
                    Ok(row) => {
                        let doc = canvas_row_to_frontend_project(&row);
                        out["bound"] = json!(canvas::node(&doc, node).is_ok_and(|v| {
                            let m = &v["metadata"];
                            ids.contains(&text(m, "taskId"))
                                && m["status"] == "success"
                                && text(m, "storageKey").starts_with("resource:")
                                && m["resourceReloadAvailable"] != true
                                && matches!(text(&m["taskOutcome"], "phase"), "" | "ready")
                        }));
                    }
                    Err(_) => {
                        out["bindingObservationFailed"] = json!(true);
                        out["bound"] = json!(false);
                    }
                }
            }
            return Ok(out);
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(200)))
            .await;
    }
}

async fn project(s: &AppState, op: &str, p: &Value) -> Result<Value> {
    let row = canvas_row(s, required(p, "canvasId")?).await?;
    let q = text(p, "query").to_lowercase();
    let page = p["page"].as_i64().unwrap_or(1).max(1);
    let size = p["pageSize"].as_i64().filter(|x| *x > 0).unwrap_or(20);
    if size > 20 || page > 10_000 || q.len() > 256 {
        return Err(issue(400, "invalid_project_search", "项目搜索每页不超过20条"));
    }
    let kind = text(p, "kind");
    let mut items = Vec::new();
    let mut total = None;
    if op == "project.canvas.search" {
        if !kind.is_empty() {
            return Err(AppError::bad_request("画布搜索不接收媒体类型").into());
        }
        if row.project_id.is_empty() {
            if page == 1 && row.title.to_lowercase().contains(&q) {
                items.push(json!({"canvasId":row.id,"title":row.title,"revision":row.revision}));
            }
            total = Some(i64::from(row.title.to_lowercase().contains(&q)));
        } else {
            let query = serde_json::from_value(
                json!({"q":q,"page":page,"pageSize":size,"projectId":row.project_id}),
            )
            .map_err(AppError::internal)?;
            let all = repo_canvas::page(s.db.pool(), &s.workspace_id, &query).await?;
            total = all["total"].as_i64();
            for item in all["projects"].as_array().into_iter().flatten() {
                items.push(json!({"canvasId":item["id"],"title":item["title"],"nodeCount":item["nodeCount"],"revision":item["revision"]}));
            }
        }
    } else {
        let doc = canvas_row_to_frontend_project(&row);
        let mut seen = BTreeSet::new();
        for n in doc["nodes"].as_array().into_iter().flatten() {
            let id = text(&n["metadata"], "assetId");
            if !id.is_empty()
                && seen.insert(id)
                && let Ok(a) = asset(s, id).await
                && (kind.is_empty() || kind == a.kind)
                && a.title.to_lowercase().contains(&q)
            {
                items.push(json!({"assetId":id,"title":a.title,"kind":a.kind}));
            }
            let ids = resource_ids(&n["metadata"]);
            if !ids.is_empty()
                && (kind.is_empty() || n["type"] == kind)
                && text(n, "title").to_lowercase().contains(&q)
            {
                let mut valid = Vec::new();
                for id in ids {
                    if ready(s, &id).await.is_ok() {
                        valid.push(id)
                    }
                }
                if !valid.is_empty() {
                    items.push(json!({"nodeId":n["id"],"title":n["title"],"kind":n["type"],"resourceIds":valid}));
                }
            }
        }
    }
    let total = if let Some(n) = total {
        n
    } else {
        let n = items.len() as i64;
        items = items
            .into_iter()
            .skip(((page - 1) * size) as usize)
            .take(size as usize)
            .collect();
        n
    };
    Ok(
        json!({"canvasId":row.id,"projectId":row.project_id,"items":items,"page":page,"pageSize":size,"total":total,"hasMore":size*page<total}),
    )
}

pub(super) async fn read(s: &AppState, op: &str, p: &Value) -> Result<Value> {
    let pool = s.db.pool();
    let owner = &s.workspace_id;
    let page = p["page"].as_i64().unwrap_or(1).max(1);
    let size = p["pageSize"].as_i64().filter(|v| *v > 0).unwrap_or(20).min(100);
    match op {
        "agent.guide" => Ok(catalog::guide()),
        "task.get" => Ok(task_view(&task(s, required(p, "taskId")?).await?)),
        "task.wait" => wait(s, p).await,
        "task.cancel" => {
            let prev = task(s, required(p, "taskId")?).await?;
            if !matches!(prev.status.as_str(), "queued" | "running" | "cancelled") {
                return Err(issue(409, "task_not_cancellable", "任务已经结束，不能取消"));
            }
            let t = repo::cancel_task(pool, owner, &prev.id)
                .await?
                .ok_or_else(|| AppError::not_found("任务不存在"))?;
            if t.status != "cancelled" {
                return Err(issue(409, "task_not_cancellable", "任务状态已经变化"));
            }
            s.worker.cancel(&t.id).await;
            Ok(
                json!({"taskId":t.id,"status":t.status,"previousStatus":prev.status,"providerCancelStatus":t.provider_cancel_status}),
            )
        }
        "canvas.get" | "canvas.nodes.get" => {
            let row = canvas_row(s, required(p, "canvasId")?).await?;
            let doc = sanitized(canvas_row_to_frontend_project(&row));
            if op == "canvas.get" {
                return Ok(json!({"canvasId":row.id,"revision":row.revision,"canvas":doc}));
            }
            let mut nodes = Vec::new();
            let mut missing = Vec::new();
            for id in p["nodeIds"].as_array().into_iter().flatten() {
                match canvas::node(&doc, id.as_str().unwrap_or_default()) {
                    Ok(n) => nodes.push(n),
                    Err(_) => missing.push(id),
                }
            }
            Ok(json!({"canvasId":row.id,"revision":row.revision,"nodes":nodes,"missingNodeIds":missing}))
        }
        "canvas.search" => {
            let q = serde_json::from_value(
                json!({"page":page,"pageSize":size,"projectId":text(p,"canvasId"),
              "sort":text(p,"sort"),"q":text(p,"query")}),
            )
            .map_err(AppError::internal)?;
            Ok(repo_canvas::page(pool, owner, &q).await?)
        }
        "asset.get" => {
            let row = asset(s, required(p, "assetId")?).await?;
            Ok(sanitized(
                json!({"asset":asset_row_to_view(&row),"assetId":row.id}),
            ))
        }
        "asset.list" => {
            let rows = repo_assets::page(
                pool,
                owner,
                &repo_assets::Filter {
                    page,
                    page_size: size,
                    query: text(p, "query").into(),
                    kind: text(p, "kind").into(),
                    category: text(p, "category").into(),
                    project: text(p, "project").into(),
                    favorite: p["favorite"] == true,
                    recent: p["recent"] == true,
                    generated: p["generated"] == true,
                    ..Default::default()
                },
            )
            .await?;
            let items: Vec<_> = rows.items.iter().map(asset_row_to_view).collect();
            Ok(sanitized(
                json!({"assets":items,"page":rows.page,"pageSize":rows.page_size,"total":rows.total,"hasMore":rows.has_more}),
            ))
        }
        "project.canvas.search" | "project.media.search" => project(s, op, p).await,
        _ => Err(issue(501, "unknown_operation", "未实现该操作")),
    }
}
