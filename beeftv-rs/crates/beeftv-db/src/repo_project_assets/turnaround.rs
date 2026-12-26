//! 只有三视图图片已持久化并写入对应角色版本，生成任务才可在同一事务中完成。
use super::*;

fn is_turnaround(input: &Value) -> bool {
    input["metadata"]["operation"] == "character_turnaround"
}

pub async fn validate_turnaround(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    input: &Value,
    task_type: &str,
) -> Result<()> {
    if !is_turnaround(input) {
        return Ok(());
    }
    context::active(db, user, project).await?;
    let meta = &input["metadata"];
    let asset = string(meta, "characterAssetId")?;
    if asset.is_empty()
        || !matches!(task_type, "image" | "canvas_image")
        || input["mode"] != "image"
    {
        return Err(invalid("三视图任务缺少目标角色或生成类型错误"));
    }
    let summary = summary_in(db, user, project, asset).await?;
    if summary["category"] != "character" || summary["character"].is_null() {
        return Err(invalid("目标角色不可用"));
    }
    if !meta["resolvedCharacterVersions"].is_null() {
        let refs = meta["resolvedCharacterVersions"]
            .as_array()
            .filter(|items| items.len() == 1)
            .ok_or_else(|| invalid("三视图任务的角色版本无效"))?;
        if refs[0]["assetId"] != asset || refs[0]["versionId"] != summary["primaryVersionId"] {
            return Err(conflict("角色版本已改变，不能将旧任务绑定到新角色版本"));
        }
    }
    Ok(())
}

fn output_resource(result: &Value) -> Result<&str> {
    if !result["mode"].is_null() && result["mode"] != "image" {
        return Err(invalid("三视图产物必须是图片"));
    }
    let image = &result["images"][0];
    let key = string(image, "storageKey")?;
    let id = string(image, "resourceId")?;
    let resource = if id.is_empty() {
        key.strip_prefix("resource:").unwrap_or("")
    } else {
        id
    };
    if resource.is_empty() || (!key.is_empty() && key != format!("resource:{resource}")) {
        return Err(invalid("三视图任务缺少已保存的图片资源"));
    }
    if !result["outputs"].is_null() {
        let first = &result["outputs"][0];
        if first["resourceId"] != resource || first["kind"] != "image" {
            return Err(conflict("三视图任务的交付资源与结果不一致"));
        }
    }
    Ok(resource)
}

pub async fn finalize_turnaround(
    db: &mut SqliteConnection,
    task: &str,
    result_json: &str,
) -> Result<()> {
    let record: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT user_id,COALESCE(project_id,''),input_json,COALESCE(prompt,''),type FROM tasks
        WHERE id=? AND status='succeeded' AND instr(input_json,'character_turnaround')>0",
    )
    .bind(task)
    .fetch_optional(&mut *db)
    .await?;
    let Some((user, project, raw, prompt, task_type)) = record else {
        return Ok(());
    };
    let input: Value = serde_json::from_str(&raw).map_err(|_| invalid("三视图任务输入无法解析"))?;
    if !is_turnaround(&input) {
        return Ok(());
    }
    let asset = string(&input["metadata"], "characterAssetId")?;
    let result: Value =
        serde_json::from_str(result_json).map_err(|_| invalid("三视图结果格式无效"))?;
    let resource = output_resource(&result)?;
    let previous:Vec<(String,String,String)>=sqlx::query_as(
        "SELECT r.role,r.resource_id,v.id FROM asset_representations r
         JOIN asset_versions v ON v.id=r.asset_version_id JOIN assets a ON a.id=v.asset_id
         JOIN project_asset_links l ON l.asset_id=a.id JOIN projects p ON p.id=l.project_id AND p.user_id=a.user_id
         WHERE r.task_id=? AND a.user_id=? AND a.id=? AND p.id=? AND r.role IN ('primary','turnaround_sheet')")
        .bind(task).bind(&user).bind(asset).bind(&project).fetch_all(&mut *db).await?;
    if !previous.is_empty() {
        if previous.len() == 2
            && previous[0].2 == previous[1].2
            && previous.iter().all(|row| row.1 == resource)
        {
            return Ok(());
        }
        return Err(conflict("三视图任务已有其他版本或资源"));
    }
    validate_turnaround(db, &user, &project, &input, &task_type).await?;
    let req = json!({"representations":[
        {"role":"turnaround_sheet","resourceId":resource,"metadata":{"source":"character_turnaround","prompt":prompt}},
        {"role":"primary","resourceId":resource,"metadata":{"source":"turnaround_sheet"}}
    ]});
    characters::write(db, &user, &project, asset, Change::Images, &req).await?;
    let changed=sqlx::query("UPDATE asset_representations SET task_id=? WHERE asset_version_id=(
        SELECT primary_version_id FROM assets WHERE id=? AND user_id=?) AND resource_id=? AND role IN ('primary','turnaround_sheet')")
        .bind(task).bind(asset).bind(&user).bind(resource).execute(&mut *db).await?;
    if changed.rows_affected() != 2 {
        return Err(conflict("三视图的版本绑定未完整写入"));
    }
    context::touch(db, &user, &project).await
}
