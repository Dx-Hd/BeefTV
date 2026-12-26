//! 沿用 Go 的操作号、字段顺序和转义，已有回执在切换后仍可核对。
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

fn invalid() -> DbError {
    DbError::Invalid("章节应用参数无效".into())
}
fn conflict() -> DbError {
    DbError::Conflict("该生成任务已有不同的章节写入回执，未覆盖原结果".into())
}
fn op(kind: &str) -> Result<&'static str> {
    match kind {
        "storyboard" => Ok("project.chapter.storyboard.apply"),
        "characters" => Ok("project.chapter.characters.apply"),
        _ => Err(invalid()),
    }
}

// Go 对 struct 按声明顺序编码，对 details/actionBeats 这样的自由映射按键排序。
fn normalized(v: &Value, fields: &[&str]) -> Result<String> {
    let mut parts = Vec::with_capacity(fields.len());
    for &k in fields {
        let x = &v[k];
        let encoded = match k {
            "shots" | "candidates" => {
                let names: &[&str] = if k == "shots" {
                    &[
                        "title",
                        "description",
                        "durationMs",
                        "revision",
                        "assetVersionIds",
                    ]
                } else {
                    &["unitId", "shotId", "name", "category", "details"]
                };
                let elements = x
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|row| normalized(row, names))
                    .collect::<Result<Vec<_>>>()?;
                format!("[{}]", elements.join(","))
            }
            "revision" => normalized(
                x,
                &[
                    "plotDescription",
                    "action",
                    "dialogue",
                    "shotSize",
                    "cameraAngle",
                    "cameraMovement",
                    "durationMs",
                    "imagePrompt",
                    "videoPrompt",
                    "negativePrompt",
                    "continuityNotes",
                    "actionBeats",
                ],
            )?,
            _ => x.to_string(),
        };
        parts.push(format!("\"{k}\":{encoded}"));
    }
    Ok(format!("{{{}}}", parts.join(",")))
}

fn digest(kind: &str, payload: &Value) -> Result<String> {
    let fields = if kind == "storyboard" {
        ["unitId", "shots"]
    } else {
        ["source", "candidates"]
    };
    let raw = normalized(payload, &fields)?
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(hex::encode(Sha256::digest(format!("{}\0{raw}", op(kind)?))))
}

pub async fn begin_apply(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: &str,
    task: &str,
    kind: &str,
    payload: &Value,
) -> Result<Option<Value>> {
    if task.is_empty() {
        return Ok(None);
    }
    if task.trim() != task || unit.is_empty() {
        return Err(invalid());
    }
    require_unit(db, project, unit).await?;
    let (pid,status,operation,input):(String,String,String,String)=sqlx::query_as(
        "SELECT coalesce(project_id,''),status,coalesce(operation,''),coalesce(input_json,'{}') FROM tasks WHERE id=? AND user_id=?")
        .bind(task).bind(user).fetch_optional(&mut *db).await?.ok_or_else(||DbError::NotFound("找不到对应的生成任务".into()))?;
    if status != "succeeded" {
        return Err(DbError::Invalid("生成任务尚未完成，不能应用结果".into()));
    }
    let input: Value = serde_json::from_str(&input).map_err(|_| invalid())?;
    let field = |key: &str| input["metadata"][key].as_str().unwrap_or("").trim();
    let source = if pid.trim().is_empty() {
        field("domainProjectId")
    } else {
        pid.trim()
    };
    if source != project
        || field("chapterId") != unit
        || (kind == "storyboard"
            && field("source") != "short-drama-chapter-storyboard"
            && operation.trim() != "storyboard")
        || (kind == "characters" && field("operation") != "chapter_character_breakdown")
    {
        return Err(DbError::Forbidden(
            "原任务不属于当前项目、章节或所需的生成类型".into(),
        ));
    }
    let prior:Option<(String,String,String,String)>=sqlx::query_as(
        "SELECT op,payload_hash,status,result_json FROM agent_op_records WHERE user_id=? AND op_id=?")
        .bind(user).bind(format!("chapter-apply:{task}")).fetch_optional(&mut *db).await?;
    let Some((operation, hash, status, body)) = prior else {
        return Ok(None);
    };
    if operation != op(kind)? || hash != digest(kind, payload)? || status != "succeeded" {
        return Err(conflict());
    }
    let mut receipt: Value = serde_json::from_str(&body).map_err(|_| conflict())?;
    if receipt["taskId"] != task
        || receipt["projectId"] != project
        || receipt["unitId"] != unit
        || receipt["kind"] != kind
    {
        return Err(conflict());
    }
    for k in ["taskId", "projectId", "unitId", "kind"] {
        receipt.as_object_mut().ok_or_else(conflict)?.remove(k);
    }
    Ok(Some(receipt))
}

#[allow(clippy::too_many_arguments)]
pub async fn finish_apply(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    unit: &str,
    task: &str,
    kind: &str,
    payload: &Value,
    output: &Value,
) -> Result<()> {
    if task.is_empty() {
        return Ok(());
    }
    let mut receipt = output.clone();
    if !receipt.is_object() || unit.is_empty() {
        return Err(invalid());
    }
    receipt["taskId"] = json!(task);
    receipt["projectId"] = json!(project);
    receipt["unitId"] = json!(unit);
    receipt["kind"] = json!(kind);
    let stamp = Utc::now().to_rfc3339();
    let result=sqlx::query("INSERT INTO agent_op_records(user_id,op_id,op,payload_hash,status,result_json,created_at,updated_at)
         VALUES(?,?,?,?,'succeeded',?,?,?) ON CONFLICT(user_id,op_id) DO NOTHING")
        .bind(user).bind(format!("chapter-apply:{task}")).bind(op(kind)?).bind(digest(kind,payload)?)
        .bind(receipt.to_string()).bind(&stamp).bind(&stamp).execute(db).await?;
    if result.rows_affected() != 1 {
        return Err(conflict());
    }
    Ok(())
}

pub async fn receipts(pool: &SqlitePool, user: &str, project: &str, ids: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    owned(&mut tx, user, project).await?;
    let mut seen = HashSet::new();
    let mut out = vec![];
    for id in ids
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty() && seen.insert(*id))
        .take(100)
    {
        let row:Option<(String,String)>=sqlx::query_as(
            "SELECT op,result_json FROM agent_op_records WHERE user_id=? AND op_id=? AND status='succeeded'")
            .bind(user).bind(format!("chapter-apply:{id}")).fetch_optional(&mut *tx).await?;
        let Some((operation, body)) = row else {
            continue;
        };
        let kind = match operation.as_str() {
            "project.chapter.storyboard.apply" => "storyboard",
            "project.chapter.characters.apply" => "characters",
            _ => continue,
        };
        let stored: Value = serde_json::from_str(&body).map_err(|_| conflict())?;
        if stored["projectId"] != project {
            continue;
        }
        if stored["taskId"] != id
            || stored["kind"] != kind
            || stored["unitId"].as_str().is_none_or(str::is_empty)
        {
            return Err(conflict());
        }
        out.push(json!({"taskId":id,"op":operation,"kind":kind,"applied":true}));
    }
    tx.commit().await?;
    Ok(json!({"receipts":out}))
}
