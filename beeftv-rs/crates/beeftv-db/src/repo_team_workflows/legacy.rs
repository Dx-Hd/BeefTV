//! 导入旧 Go 存档时保留模板、历史版本和运行编号。旧运行不具备 Rust 的授权快照，查询绝不触发计费。
use super::*;
use serde_json::{Value, json};
use sqlx::SqliteConnection;

async fn exists(tx: &mut SqliteConnection, name: &str) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
    )
    .bind(name)
    .fetch_one(tx)
    .await?)
}
pub(super) async fn import(pool: &SqlitePool) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !exists(&mut tx, "dxtv_team_canvas_workflows").await? {
        return Ok(());
    }
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS rs_imported_team_workflows(
        team_id TEXT NOT NULL, template_id TEXT NOT NULL,PRIMARY KEY(team_id,template_id))",
    )
    .execute(&mut *tx)
    .await?;
    // 不能把另一个已存在的模板 ID 视为同一份配方，即使所有者或名称恰好相同。
    sqlx::query(
        "INSERT INTO rs_imported_team_workflows(team_id,template_id)
       SELECT t.team_id,t.id FROM dxtv_team_canvas_workflows t
       WHERE EXISTS(SELECT 1 FROM canvas_workflows w WHERE w.id=t.id)
          OR EXISTS(SELECT 1 FROM canvas_workflow_revisions r WHERE r.template_id=t.id)
       ON CONFLICT DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    // 独立导入标记防止后续启动复活在 Rust 中已删除的模板。
    sqlx::query("INSERT INTO canvas_workflows(id,user_id,revision,name,description,definition_json,recipe_cipher,created_at,updated_at)
         SELECT t.id,t.team_id,max(t.revision,1),coalesce(t.name,''),coalesce(t.description,''),coalesce(t.definition_json,'{}'),'',
             coalesce(cast(t.created_at AS TEXT),''),coalesce(cast(t.updated_at AS TEXT),'')
         FROM dxtv_team_canvas_workflows t WHERE t.team_id<>'' AND t.id<>''
           AND NOT EXISTS(SELECT 1 FROM rs_imported_team_workflows i WHERE i.team_id=t.team_id AND i.template_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM canvas_workflows w WHERE w.id=t.id)").execute(&mut *tx).await?;
    if exists(&mut tx, "dxtv_team_canvas_workflow_revisions").await? {
        sqlx::query("INSERT INTO canvas_workflow_revisions(template_id,revision,user_id,name,description,definition_json,recipe_cipher)
          SELECT r.template_id,r.revision,r.team_id,coalesce(r.name,''),coalesce(r.description,''),coalesce(r.definition_json,'{}'),''
          FROM dxtv_team_canvas_workflow_revisions r JOIN canvas_workflows t ON t.user_id=r.team_id AND t.id=r.template_id
          WHERE r.revision>0 AND NOT EXISTS(SELECT 1 FROM rs_imported_team_workflows i WHERE i.team_id=r.team_id AND i.template_id=r.template_id)
          ON CONFLICT(template_id,revision) DO NOTHING").execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO rs_imported_team_workflows(team_id,template_id)
       SELECT t.team_id,t.id FROM dxtv_team_canvas_workflows t JOIN canvas_workflows w ON w.user_id=t.team_id AND w.id=t.id
       WHERE true ON CONFLICT DO NOTHING").execute(&mut *tx).await?;
    if exists(&mut tx, "dxtv_team_canvas_workflow_runs").await? {
        let steps = exists(&mut tx, "dxtv_team_canvas_workflow_run_steps").await?;
        let runs=sqlx::query_scalar::<_,String>(
         "SELECT json_object('id',r.id,'teamId',team_id,'memberId',member_id,'templateId',template_id,'templateName',template_name,
             'templateRevision',template_revision,'clientOperationId',client_operation_id,'canvasId',canvas_id,'instanceId',instance_id,
             'sourceCanvasRevision',source_canvas_revision,'canvasRevision',canvas_revision,'canvasNodeId',canvas_node_id,
             'stepOperationId',step_operation_id,'nodeId',node_id,'title',node_title,'status',status,'points',confirmed_points,
             'chargeId',coalesce(charge_id,''),'taskId',coalesce(task_id,''),'resourceId',coalesce(resource_id,''),'error',coalesce(error,''),
             'createdAt',coalesce(cast(created_at AS TEXT),''),'updatedAt',coalesce(cast(updated_at AS TEXT),''))
            FROM dxtv_team_canvas_workflow_runs r
            WHERE team_id<>'' AND member_id<>'' AND id<>'' AND NOT EXISTS(SELECT 1 FROM team_workflow_journal j
                WHERE j.id=r.id OR (j.team_id=r.team_id AND j.member_id=r.member_id AND j.operation_id=r.client_operation_id))
            ORDER BY created_at DESC,id DESC")
            .fetch_all(&mut *tx).await?;
        for raw in runs {
            let view = serde_json::from_str(&raw).map_err(|_| invalid())?;
            project(&mut tx, view, steps).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

fn invalid() -> DbError {
    DbError::Invalid("旧团队工作流运行记录损坏".into())
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn step(v: &Value) -> Value {
    let status = match text(&v["status"]) {
        "waiting_confirmation" | "waiting_next" => "pending",
        "submitting" | "checking" => "running",
        s => s,
    };
    json!({"nodeId":v["nodeId"],"title":v["title"],"status":status,"resourceId":v["resourceId"],"taskId":v["taskId"],"error":v["error"]})
}
async fn project(tx: &mut SqliteConnection, mut v: Value, has_steps: bool) -> Result<(), DbError> {
    let team = text(&v["teamId"]).to_owned();
    let id = text(&v["id"]).to_owned();
    let rows = if has_steps {
        sqlx::query_scalar::<_,String>("SELECT json_object('nodeId',node_id,'title',node_title,'status',status,'canvasNodeId',canvas_node_id,
           'previous',coalesce(previous_canvas_node_id,''),'reference',coalesce(reference_resource_id,''),'stepOperationId',step_operation_id,
           'taskId',coalesce(task_id,''),'resourceId',coalesce(resource_id,''),'error',coalesce(error,''))
           FROM dxtv_team_canvas_workflow_run_steps WHERE team_id=? AND run_id=? ORDER BY sequence")
           .bind(&team).bind(&id).fetch_all(&mut *tx).await?
           .into_iter().map(|s|serde_json::from_str::<Value>(&s).map_err(|_|invalid())).collect::<Result<Vec<_>,_>>()?
    } else {
        Vec::new()
    };
    if v["status"] == "submitting" {
        v["status"] = json!("checking");
    }
    let mut steps = vec![];
    if rows.is_empty() {
        steps.push(step(&v));
    } else {
        for (index, row) in rows.iter().enumerate() {
            steps.push(step(row));
            if row["stepOperationId"] == v["stepOperationId"] {
                v["stepIndex"] = json!(index);
                v["referenceNodeId"] = row["previous"].clone();
                v["referenceResourceId"] = row["reference"].clone();
            }
        }
    }
    let definition=sqlx::query_scalar::<_,String>(
       "SELECT definition_json FROM canvas_workflow_revisions WHERE user_id=?1 AND template_id=?2 AND revision=?3
        UNION ALL SELECT definition_json FROM canvas_workflows WHERE user_id=?1 AND id=?2 AND revision=?3 LIMIT 1")
       .bind(&team).bind(text(&v["templateId"])).bind(v["templateRevision"].as_i64().unwrap_or_default()).fetch_optional(&mut *tx).await?
       .and_then(|s|serde_json::from_str::<Value>(&s).ok()).unwrap_or_default();
    let mut outputs = vec![];
    let targets = definition["outputNodeIds"]
        .as_array()
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| vec![v["nodeId"].clone()]);
    for target in targets {
        if let Some(saved) = steps.iter().find(|s| {
            s["nodeId"] == target
                && s["status"] == "succeeded"
                && !text(&s["resourceId"]).is_empty()
        }) {
            outputs.push(
                json!({"nodeId":target,"mediaType":"image","resourceId":saved["resourceId"]}),
            );
        }
    }
    if let Some(edges) = definition["edges"].as_array() {
        let mut refs = edges
            .iter()
            .filter(|e| e["toNodeId"] == v["nodeId"])
            .collect::<Vec<_>>();
        refs.sort_by_key(|e| e["order"].as_u64().unwrap_or(0));
        let parents = refs
            .iter()
            .filter_map(|e| {
                rows.iter()
                    .find(|r| r["nodeId"] == e["fromNodeId"] && !text(&r["resourceId"]).is_empty())
            })
            .collect::<Vec<_>>();
        if let Some(first) = parents.first() {
            v["referenceNodeId"] = first["canvasNodeId"].clone();
            v["referenceResourceId"] = first["resourceId"].clone();
            v["referenceNodeIds"] = json!(
                parents
                    .iter()
                    .map(|r| &r["canvasNodeId"])
                    .collect::<Vec<_>>()
            );
            v["referenceResourceIds"] =
                json!(parents.iter().map(|r| &r["resourceId"]).collect::<Vec<_>>());
        }
    }
    if steps.len() > 1 {
        v["stepCount"] = json!(steps.len());
    }
    v["steps"] = json!(steps);
    v["outputs"] = json!(outputs);
    v["legacyReadOnly"] = json!(true);
    let hash = intent(
        text(&v["templateId"]),
        text(&v["canvasId"]),
        text(&v["instanceId"]),
        v["sourceCanvasRevision"].as_i64().unwrap_or_default(),
        v["templateRevision"].as_i64().unwrap_or_default(),
    );
    // 负版本是不可执行的历史快照。保留旧在途状态，以占住原实例和操作号。
    sqlx::query("INSERT INTO team_workflow_journal(id,team_id,member_id,operation_id,request_hash,canvas_id,instance_id,template_id,
          status,version,state_json,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,-1,?,?,?) ON CONFLICT DO NOTHING")
        .bind(id).bind(team).bind(text(&v["memberId"])).bind(text(&v["clientOperationId"])).bind(hash)
        .bind(text(&v["canvasId"])).bind(text(&v["instanceId"])).bind(text(&v["templateId"])).bind(text(&v["status"]))
        .bind(v.to_string()).bind(text(&v["createdAt"])).bind(text(&v["updatedAt"])).execute(&mut *tx).await?;
    Ok(())
}
