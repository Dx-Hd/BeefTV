use super::*;
use std::collections::HashSet;

pub(super) async fn list(
    db: &mut SqliteConnection,
    project: &str,
    q: &Filter,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Value>, i64)> {
    let query = "FROM project_asset_candidates WHERE project_id=? AND (?='' OR unit_id=?)
        AND (?='' OR status=?) AND (?='' OR category=?) AND instr(lower(name),lower(?))>0";
    let statement=format!("SELECT json_object('id',id,'projectId',project_id,'unitId',COALESCE(unit_id,''),
        'shotId',COALESCE(shot_id,''),'name',name,'category',category,'source',COALESCE(source,''),'status',status,
        'detailsJson',COALESCE(details_json,'{{}}'),'resolvedAssetId',COALESCE(resolved_asset_id,''),
        'createdAt',created_at,'updatedAt',updated_at) {query} ORDER BY created_at DESC,rowid LIMIT ? OFFSET ?");
    let rows: Vec<JsonValue> = sqlx::query_scalar(&statement)
        .bind(project)
        .bind(q.unit_id.trim())
        .bind(q.unit_id.trim())
        .bind(q.status.trim())
        .bind(q.status.trim())
        .bind(q.category.trim())
        .bind(q.category.trim())
        .bind(q.q.trim())
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *db)
        .await?;
    let total = if limit < 0 {
        rows.len() as i64
    } else {
        sqlx::query_scalar(&format!("SELECT COUNT(*) {query}"))
            .bind(project)
            .bind(q.unit_id.trim())
            .bind(q.unit_id.trim())
            .bind(q.status.trim())
            .bind(q.status.trim())
            .bind(q.category.trim())
            .bind(q.category.trim())
            .bind(q.q.trim())
            .fetch_one(db)
            .await?
    };
    Ok((rows.into_iter().map(|row| row.0).collect(), total))
}

pub async fn candidates(pool: &SqlitePool, user: &str, project: &str, q: Filter) -> Result<Value> {
    let (page, size, offset) = q.bounds(200, 100)?;
    let mut tx = pool.begin().await?;
    context::owned(&mut tx, user, project).await?;
    let (items, total) = list(&mut tx, project, &q, size, offset).await?;
    tx.commit().await?;
    Ok(
        json!({"candidates":items,"total":total,"page":page,"pageSize":size,"hasMore":offset.saturating_add(size)<total}),
    )
}

fn validate_portrait(details: &Value) -> Result<()> {
    let includes = |k: &str| details[k].as_str().is_some_and(|s| !s.trim().is_empty());
    if !["role", "voiceLanguage", "voiceAge", "voiceTimbre"]
        .into_iter()
        .all(includes)
        || [
            "appearance",
            "clothing",
            "physique",
            "personality",
            "consistencyPrompt",
            "multiViewPrompt",
        ]
        .iter()
        .filter(|k| includes(k))
        .count()
            < 3
    {
        return Err(invalid("角色候选必须包含剧情定位、稳定设定和声音画像"));
    }
    Ok(())
}

fn key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn aliases(details: &Value) -> impl Iterator<Item = &str> {
    details["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn identities(name: &str, category: &str, details: &Value) -> Vec<String> {
    std::iter::once(name)
        .chain(aliases(details))
        .map(key)
        .filter(|s| !s.is_empty())
        .map(|s| format!("{category}:{s}"))
        .collect()
}

async fn known(db: &mut SqliteConnection, user: &str, project: &str) -> Result<HashSet<String>> {
    let rows:Vec<(String,String,String)>=sqlx::query_as(
        "SELECT name,category,COALESCE(details_json,'{}') FROM project_asset_candidates WHERE project_id=?
        UNION ALL SELECT a.title,COALESCE(a.category,''),COALESCE(json_extract(a.payload_json,'$.data.definition'),'{}')
        FROM assets a JOIN project_asset_links l ON a.id=l.asset_id WHERE l.project_id=? AND a.user_id=?")
        .bind(project).bind(project).bind(user).fetch_all(db).await?;
    let mut keys = HashSet::new();
    for (name, category, raw) in rows {
        keys.extend(identities(
            &name,
            &category,
            &serde_json::from_str(&raw).unwrap_or_default(),
        ));
    }
    Ok(keys)
}

pub async fn create_candidates(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    req: Value,
) -> Result<Value> {
    let task = string(&req, "sourceTaskId")?;
    let source = string(&req, "source")?;
    let items = req["candidates"]
        .as_array()
        .filter(|a| a.len() <= 100 && (!a.is_empty() || !task.is_empty()))
        .ok_or_else(|| invalid("资产候选数量必须在 1 到 100 之间"))?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let mut unit = String::new();
    let mut normalized = Vec::new();
    for item in items {
        let name = string(item, "name")?;
        let category = category(string(item, "category")?)?;
        let chapter = string(item, "unitId")?;
        let shot = string(item, "shotId")?;
        if key(name).is_empty() {
            return Err(invalid("素材候选名称无效"));
        }
        if !task.is_empty() && (chapter.is_empty() || !unit.is_empty() && chapter != unit) {
            return Err(DbError::Forbidden("同一任务只能写入原章节".into()));
        }
        if !chapter.is_empty() {
            context::require_unit(&mut tx, project, chapter).await?;
            unit = chapter.to_owned();
        }
        if !shot.is_empty() {
            let belongs:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM shots WHERE id=? AND project_id=? AND (?='' OR unit_id=?))")
                .bind(shot).bind(project).bind(chapter).bind(chapter).fetch_one(&mut *tx).await?;
            if !belongs {
                return Err(missing());
            }
        }
        let details = &item["details"];
        if !details.is_null() && !details.is_object() {
            return Err(invalid("候选详情必须为对象"));
        }
        if category == "character" {
            if source != "chapter_character_extract" || chapter.is_empty() {
                return Err(invalid("角色候选只能从项目章节提取"));
            }
            validate_portrait(details)?;
        }
        normalized.push(json!({"name":name,"unitId":chapter,"shotId":shot,"category":category,"details":details}));
    }
    if !task.is_empty() && items.is_empty() {
        unit = sqlx::query_scalar::<_, String>(
            "SELECT COALESCE(json_extract(input_json,'$.metadata.chapterId'),'')
            FROM tasks WHERE id=? AND user_id=? AND json_valid(input_json)",
        )
        .bind(task)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(missing)?;
    }
    let payload = json!({"source":source,"candidates":normalized});
    if let Some(receipt) =
        context::begin_apply(&mut tx, user, project, &unit, task, "characters", &payload).await?
    {
        tx.commit().await?;
        return Ok(receipt);
    }
    let mut seen = known(&mut tx, user, project).await?;
    let mut inserted = Vec::new();
    let now = stamp();
    for item in &normalized {
        let name = string(item, "name")?;
        let cat = string(item, "category")?;
        let keys = identities(name, cat, &item["details"]);
        if keys.iter().any(|key| seen.contains(key)) {
            continue;
        }
        seen.extend(keys);
        let id = uid();
        let details = if item["details"].is_null() {
            "{}".to_owned()
        } else {
            item["details"].to_string()
        };
        sqlx::query("INSERT INTO project_asset_candidates(id,project_id,unit_id,shot_id,name,name_key,category,status,source,
            details_json,resolved_asset_id,created_at,updated_at) VALUES(?,?,?,?,?,?,?,'pending_confirmation',?,?,'',?,?)")
            .bind(&id).bind(project).bind(string(item,"unitId")?).bind(string(item,"shotId")?).bind(name).bind(key(name)).bind(cat)
            .bind(source).bind(&details).bind(&now).bind(&now).execute(&mut *tx).await?;
        inserted.push(json!({"id":id,"projectId":project,"unitId":item["unitId"],"shotId":item["shotId"],
            "name":name,"category":cat,"status":"pending_confirmation","source":source,"detailsJson":details,
            "resolvedAssetId":"","createdAt":now,"updatedAt":now}));
    }
    if !inserted.is_empty() {
        context::touch(&mut tx, user, project).await?;
    }
    let output = json!({"candidates":inserted});
    context::finish_apply(
        &mut tx,
        user,
        project,
        &unit,
        task,
        "characters",
        &payload,
        &output,
    )
    .await?;
    tx.commit().await?;
    Ok(output)
}

fn merge(old: &Value, next: &Value, prior: &str, name: &str) -> Result<Value> {
    let mut existing = old
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("角色原设定格式无效"))?;
    for (k, v) in next
        .as_object()
        .ok_or_else(|| invalid("角色候选格式无效"))?
    {
        if k != "aliases"
            && existing.get(k).is_none_or(|val| {
                val.is_null()
                    || val.as_str().is_some_and(|s| s.trim().is_empty())
                    || val.as_array().is_some_and(Vec::is_empty)
            })
        {
            existing.insert(k.clone(), v.clone());
        }
    }
    let mut seen = HashSet::from([prior.trim().to_lowercase()]);
    let names: Vec<_> = aliases(old)
        .chain(aliases(next))
        .chain(std::iter::once(name))
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(s.to_lowercase()))
        .collect();
    existing.insert("aliases".into(), json!(names));
    Ok(Value::Object(existing))
}

pub async fn confirm(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    candidate: &str,
    request: Value,
) -> Result<Value> {
    if !request.is_object() {
        return Err(invalid("请核对候选确认参数"));
    }
    let selected = string(&request, "assetId")?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let (name,category,raw,status):(String,String,String,String)=sqlx::query_as(
        "SELECT name,category,details_json,status FROM project_asset_candidates WHERE project_id=? AND id=?")
        .bind(project).bind(candidate).fetch_optional(&mut *tx).await?.ok_or_else(missing)?;
    if status != "pending_confirmation" {
        return Err(conflict("素材候选已处理"));
    }
    let details: Value = serde_json::from_str(&raw).map_err(|_| invalid("候选设定格式无效"))?;
    let now = stamp();
    let target = if category == "character" {
        if selected.is_empty() {
            characters::write(
                &mut tx,
                user,
                project,
                "",
                Change::Create,
                &json!({"name":name,"definition":details}),
            )
            .await?
        } else {
            let prior = summary_in(&mut tx, user, project, selected).await?;
            let title = string(&prior, "title")?;
            let definition = merge(&prior["character"]["definition"], &details, title, &name)?;
            characters::write(
                &mut tx,
                user,
                project,
                selected,
                Change::Edit,
                &json!({"name":title,"definition":definition,
                "versionId":prior["primaryVersionId"]}),
            )
            .await?
        }
    } else if selected.is_empty() {
        let id = uid();
        let doc = json!({"id":id,"kind":"text","category":category,"status":"confirmed","primaryVersionId":uid(),
            "title":name,"tags":[],"data":{"content":""},"createdAt":now,"updatedAt":now});
        write::insert_confirmed(&mut tx, user, project, &doc, &raw, "", "").await?;
        id
    } else {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE id=? AND user_id=?)")
                .bind(selected)
                .bind(user)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(missing());
        }
        write::link_in(&mut tx, user, project, &json!({"assetId":selected}))
            .await?
            .0
    };
    let changed = sqlx::query(
        "UPDATE project_asset_candidates SET resolved_asset_id=?,status='confirmed',updated_at=?
        WHERE project_id=? AND id=? AND status='pending_confirmation'",
    )
    .bind(&target)
    .bind(now)
    .bind(project)
    .bind(candidate)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(conflict("素材候选已处理"));
    }
    context::touch(&mut tx, user, project).await?;
    let asset = summary_in(&mut tx, user, project, &target).await?;
    tx.commit().await?;
    Ok(json!({"asset":asset}))
}
