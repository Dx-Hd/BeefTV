//! 按账号和会话保存完整消息列表，删除标记可抵御离线旧草稿回流。
use super::*;
use std::collections::HashSet;

const LIMIT: usize = 4 << 20;
const SELECT: &str =
    "SELECT conversation_id id,revision,CAST(updated_at AS TEXT) updated_at,deleted,document,
    COALESCE(import_hash,'') import_hash FROM creation_conversations WHERE user_id=?";

#[derive(FromRow)]
struct Row {
    id: String,
    revision: i64,
    updated_at: String,
    deleted: bool,
    document: String,
    import_hash: String,
}
impl Row {
    fn view(&self) -> Result<Value> {
        let mut v = json!({"id":self.id,"revision":self.revision,"updatedAt":self.updated_at});
        if self.deleted {
            v["deleted"] = json!(true);
        } else {
            v["document"] = serde_json::from_str(&self.document)
                .map_err(|_| conflict("对话数据损坏，未覆盖原记录"))?;
        }
        Ok(v)
    }
}
fn checked(id: &str, import: bool) -> Result<&str> {
    let s = id.trim();
    if s.is_empty()
        || s.len() > if import { 160 } else { 80 }
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b) || (!import && b == b'~'))
    {
        return Err(invalid("创作对话标识无效"));
    }
    Ok(s)
}
fn stale() -> DbError {
    conflict("对话已更新，当前草稿未覆盖已保存内容")
}
fn transient(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let s = s.trim_start().to_ascii_lowercase();
        s.starts_with("blob:") || s.starts_with("data:") || signed(&s)
    })
}
fn clean(v: &mut Value, key: &str) -> Result<()> {
    match v {
        Value::Object(fields) => {
            let attachment = key == "attachment";
            let stored = ["storageKey", "storage_key"].iter().any(|k| {
                fields
                    .get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            });
            let mut discard = Vec::new();
            for (name, value) in fields.iter_mut() {
                if sensitive(name) {
                    return Err(invalid("对话不能包含凭据"));
                }
                let normalized = name.trim().to_ascii_lowercase().replace('_', "");
                if matches!(
                    normalized.as_str(),
                    "dataurl"
                        | "url"
                        | "previewurl"
                        | "poster"
                        | "src"
                        | "thumbnail"
                        | "thumbnailurl"
                        | "imageurl"
                ) && transient(value)
                {
                    if attachment && !stored {
                        return Err(invalid("附件没有可恢复的存储引用"));
                    }
                    discard.push(name.clone());
                    continue;
                }
                clean(value, &normalized)?;
            }
            for name in discard {
                fields.remove(&name);
            }
        }
        Value::Array(rows) => {
            if key == "resulturls" {
                rows.retain(|item| !transient(item));
            }
            for row in rows {
                if key == "attachments" && !row.is_object() {
                    return Err(invalid("对话附件格式无效"));
                }
                clean(
                    row,
                    if key == "attachments" {
                        "attachment"
                    } else {
                        ""
                    },
                )?;
            }
        }
        Value::String(s) if signed(s) => return Err(invalid("请移除临时签名链接")),
        _ => {}
    }
    Ok(())
}
fn normalize(mut doc: Value, path: Option<&str>) -> Result<(String, String)> {
    clean(&mut doc, "")?;
    let id = checked(string(&doc, "id"), false)?.to_string();
    if path.is_some_and(|p| p != id) {
        return Err(invalid("对话标识与路径不一致"));
    }
    doc["id"] = json!(id);
    let title = string(&doc, "title");
    if !doc["title"].is_null() && !doc["title"].is_string() {
        return Err(invalid("对话标题无效"));
    }
    doc["title"] = if title.is_empty() {
        json!("新创作")
    } else {
        json!(title.chars().take(120).collect::<String>())
    };
    if !doc["canvasId"].is_null() {
        let canvas = doc["canvasId"]
            .as_str()
            .ok_or_else(|| invalid("画布 ID 无效"))?
            .trim();
        if !canvas.is_empty() {
            doc["canvasId"] = json!(checked(canvas, false)?);
        }
    }
    if doc["messages"].is_null() {
        doc["messages"] = json!([])
    }
    let messages = doc["messages"]
        .as_array_mut()
        .ok_or_else(|| invalid("消息列表无效"))?;
    let mut seen = HashSet::new();
    for item in messages {
        let message = checked(string(item, "id"), false)?.to_string();
        if !seen.insert(message.clone()) {
            return Err(invalid("消息标识重复"));
        }
        item["id"] = json!(message);
        let role = string(item, "role");
        if !matches!(role, "user" | "assistant") {
            return Err(invalid("消息角色无效"));
        }
        item["role"] = json!(role);
        if !item["mode"].is_null() {
            let mode = item["mode"]
                .as_str()
                .ok_or_else(|| invalid("对话模式无效"))?
                .trim();
            if !matches!(mode, "" | "text" | "image" | "video") {
                return Err(invalid("对话模式无效"));
            }
            item["mode"] = json!(mode);
        }
        if !item["taskIds"].is_null() {
            let mut unique = HashSet::new();
            let mut ids = vec![];
            for raw in item["taskIds"]
                .as_array()
                .ok_or_else(|| invalid("消息任务列表无效"))?
            {
                let tid = checked(raw.as_str().unwrap_or_default(), false)?;
                if unique.insert(tid) {
                    ids.push(tid)
                }
            }
            item["taskIds"] = json!(ids);
        }
    }
    let doc = json_text(&doc);
    if doc.len() > LIMIT {
        return Err(invalid("对话内容过大"));
    }
    Ok((id, doc))
}

async fn load(db: &mut SqliteConnection, user: &str, id: &str) -> Result<Option<Row>> {
    Ok(sqlx::query_as(&format!("{SELECT} AND conversation_id=?"))
        .bind(user)
        .bind(id)
        .fetch_optional(db)
        .await?)
}
pub async fn list(pool: &SqlitePool, user: &str) -> Result<Value> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "{SELECT} ORDER BY updated_at DESC,conversation_id"
    ))
    .bind(user)
    .fetch_all(pool)
    .await?;
    let mut conversations = vec![];
    let mut deleted = vec![];
    for row in rows {
        if row.deleted {
            deleted.push(row.id)
        } else {
            conversations.push(row.view()?)
        }
    }
    Ok(json!({"conversations":conversations,"deletedIds":deleted}))
}
pub async fn get(pool: &SqlitePool, user: &str, id: &str) -> Result<Value> {
    let mut db = pool.acquire().await?;
    load(&mut db, user, checked(id, false)?)
        .await?
        .filter(|v| !v.deleted)
        .ok_or_else(missing)?
        .view()
}

async fn insert(
    db: &mut SqliteConnection,
    user: &str,
    id: &str,
    doc: &str,
    deleted: bool,
    operation: Option<&str>,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO creation_conversations(user_id,conversation_id,revision,document,deleted,import_operation_id,import_hash,created_at,updated_at)
        VALUES(?1,?2,1,?3,?4,?5,?6,?7,?7)")
        .bind(user).bind(id).bind(doc).bind(deleted).bind(operation).bind(operation.map(|_|digest(doc))).bind(&now).execute(db).await?;
    Ok(())
}
async fn replace(
    db: &mut SqliteConnection,
    user: &str,
    row: &Row,
    doc: &str,
    deleted: bool,
) -> Result<()> {
    let written = sqlx::query(
        "UPDATE creation_conversations SET revision=revision+1,updated_at=?,document=?,deleted=?
         WHERE user_id=? AND conversation_id=? AND deleted=0 AND revision=?",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(doc)
    .bind(deleted)
    .bind(user)
    .bind(&row.id)
    .bind(row.revision)
    .execute(db)
    .await?;
    if written.rows_affected() != 1 {
        return Err(stale());
    }
    Ok(())
}
pub async fn save(
    pool: &SqlitePool,
    user: &str,
    id: &str,
    revision: i64,
    body: Option<Value>,
) -> Result<Value> {
    if revision < 0 {
        return Err(invalid("对话版本无效"));
    }
    let id = checked(id, false)?;
    let document = body
        .map(|v| normalize(v, Some(id)).map(|(_, doc)| doc))
        .transpose()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let existing = load(&mut tx, user, id).await?;
    if let Some(row) = existing {
        if row.deleted {
            if document.is_some() {
                return Err(DbError::ConversationDeleted);
            }
            return row.view();
        }
        if row.revision != revision {
            if revision.checked_add(1) == Some(row.revision)
                && document.as_deref() == Some(&row.document)
            {
                return row.view();
            }
            return Err(stale());
        }
        replace(
            &mut tx,
            user,
            &row,
            document.as_deref().unwrap_or(&row.document),
            document.is_none(),
        )
        .await?;
    } else {
        if revision != 0 {
            return Err(if document.is_none() {
                missing()
            } else {
                stale()
            });
        }
        insert(
            &mut tx,
            user,
            id,
            document.as_deref().unwrap_or("{}"),
            document.is_none(),
            None,
        )
        .await?;
    }
    let saved = load(&mut tx, user, id).await?.ok_or_else(missing)?.view()?;
    tx.commit().await?;
    Ok(saved)
}
pub async fn import(
    pool: &SqlitePool,
    user: &str,
    operation: &str,
    client_hash: &str,
    doc: Value,
) -> Result<Value> {
    let op = checked(operation, true)?;
    let (id, body) = normalize(doc, None)?;
    let expected = digest(&body);
    if !client_hash.is_empty() && client_hash != expected {
        return Err(stale());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let prior = sqlx::query_as::<_, Row>(&format!("{SELECT} AND import_operation_id=?"))
        .bind(user)
        .bind(op)
        .fetch_optional(&mut *tx)
        .await?;
    let (item, imported) = if let Some(row) = prior {
        if row.import_hash != expected || row.id != id {
            return Err(stale());
        }
        (row, false)
    } else if let Some(row) = load(&mut tx, user, &id).await? {
        (row, false)
    } else {
        insert(&mut tx, user, &id, &body, false, Some(op)).await?;
        (load(&mut tx, user, &id).await?.ok_or_else(missing)?, true)
    };
    let doc = item.view()?;
    tx.commit().await?;
    Ok(json!({"imported":imported,"id":id,"deleted":item.deleted,"conversation":doc}))
}

pub struct Delivery {
    pub content: String,
    pub resource_id: String,
    pub kind: String,
}

pub async fn attach(
    pool: &SqlitePool,
    user: &str,
    op: &str,
    params: &Value,
    resolve: impl FnOnce(&TaskRow, usize) -> Result<Delivery>,
) -> Result<Value> {
    let id = checked(string(params, "conversationId"), false)?;
    let message_id = checked(string(params, "messageId"), false)?;
    let task_id = checked(string(params, "taskId"), false)?;
    let index = match params.get("outputIndex") {
        None => 0,
        Some(n) => n
            .as_u64()
            .filter(|i| *i <= i32::MAX as u64)
            .ok_or_else(|| invalid("产物序号无效"))? as usize,
    };
    let key = format!("attach-message:{task_id}:{message_id}:{index}");
    if !op.is_empty() && op != key {
        return Err(invalid("操作号与任务、消息或产物序号不符"));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let task =
        sqlx::query_as::<_, TaskRow>(&format!("{} WHERE user_id=? AND id=?", repo::TASK_SELECT))
            .bind(user)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(missing)?;
    if task.status != "succeeded" {
        return Err(conflict("任务尚未成功，不能写入对话"));
    }
    let input: Value =
        serde_json::from_str(&task.input_json).map_err(|_| invalid("任务记录无效"))?;
    for field in [&input, &input["metadata"]] {
        for (k, expected) in [("conversationId", id), ("messageId", message_id)] {
            let value = string(field, k);
            if !value.is_empty() && value != expected {
                return Err(conflict("任务已指定其他对话或消息"));
            }
        }
    }
    let row = load(&mut tx, user, id).await?.ok_or_else(missing)?;
    let mut receipt = json!({"op":"conversation.message.attach","opId":key,"caller":"manual","replayed":false,"result":{
        "bindingStatus":"bound","effectKey":key,"conversationId":id,"messageId":message_id,
        "taskId":task_id,"outputIndex":index,"revision":row.revision
    }});
    if row.deleted {
        receipt["result"]["bindingStatus"] = json!("deleted");
        return Ok(receipt);
    }
    let mut doc = row.view()?["document"].take();
    let target = doc["messages"]
        .as_array_mut()
        .and_then(|rows| rows.iter_mut().find(|v| v["id"] == message_id))
        .ok_or_else(missing)?;
    if target["role"] != "assistant"
        || !target["taskIds"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|v| v == task_id))
    {
        return Err(DbError::MessageTaskMismatch);
    }
    let data = resolve(&task, index)?;
    let urls = if data.kind == "text" {
        if data.content.trim().is_empty() || index != 0 {
            return Err(invalid("文本任务结果或序号无效"));
        }
        vec![]
    } else {
        if data.resource_id.is_empty()||!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM resources WHERE user_id=? AND id=? AND kind=? AND status='ready')")
            .bind(user).bind(&data.resource_id).bind(&data.kind).fetch_one(&mut *tx).await?{return Err(conflict("任务产物未就绪或不可用"))}
        receipt["result"]["resourceId"] = json!(data.resource_id);
        receipt["result"]["storageKey"] = json!(format!("resource:{}", data.resource_id));
        vec![format!("/api/resources/{}/file", data.resource_id)]
    };
    let replay = target["generationEffectKeys"]
        .as_array()
        .is_some_and(|keys| keys.iter().any(|v| v == &key));
    if !replay {
        for (field, values) in [
            ("generationEffectKeys", std::slice::from_ref(&key)),
            ("resultUrls", urls.as_slice()),
        ] {
            if values.is_empty() {
                continue;
            }
            if target[field].is_null() {
                target[field] = json!([])
            }
            let list = target[field]
                .as_array_mut()
                .ok_or_else(|| invalid("消息产物记录无效"))?;
            for value in values {
                if !list.iter().any(|v| v == value) {
                    list.push(json!(value));
                }
            }
        }
        target["status"] = json!("done");
        target["content"] = json!(data.content);
        let (_, body) = normalize(doc, Some(id))?;
        replace(&mut tx, user, &row, &body, false).await?;
        doc = serde_json::from_str(&body).map_err(|_| invalid("消息内容无效"))?;
    }
    receipt["replayed"] = json!(replay);
    let result = &mut receipt["result"];
    result["alreadyBound"] = json!(replay);
    result["revision"] = json!(row.revision + i64::from(!replay));
    result["mediaType"] = json!(data.kind);
    result["content"] = json!(data.content);
    result["resultUrls"] = json!(urls);
    result["message"] = doc["messages"]
        .as_array()
        .and_then(|list| list.iter().find(|m| m["id"] == message_id))
        .cloned()
        .ok_or_else(missing)?;
    result["conversation"] = doc;
    tx.commit().await?;
    Ok(receipt)
}
