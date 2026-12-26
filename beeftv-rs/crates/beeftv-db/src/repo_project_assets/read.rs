use super::*;

// 只从项目链接读取，单条与列表共享来源、版本数和引用角色的计算。
const QUERY: &str = r#"SELECT a.id,a.title,a.kind,a.status,a.category,COALESCE(a.primary_version_id,'') primary_id,
    COALESCE(l.folder_id,'') folder,COALESCE(l.position,0) position,CAST(a.updated_at AS TEXT) modified,
    COALESCE(a.payload_json,'{}') payload,(SELECT COUNT(*) FROM asset_versions WHERE asset_id=a.id) versions,
    (SELECT json_group_array(role) FROM (
        SELECT r.role FROM shot_asset_references r JOIN shots s ON s.id=r.shot_id
        JOIN asset_versions v ON v.id=r.asset_version_id WHERE v.asset_id=a.id AND s.project_id=p.id
        UNION SELECT r.role FROM asset_representations r JOIN asset_versions v ON v.id=r.asset_version_id
            WHERE v.asset_id=a.id ORDER BY role
    ) WHERE COALESCE(role,'')<>'') usages
    FROM project_asset_links l JOIN projects p ON p.id=l.project_id JOIN assets a ON a.id=l.asset_id AND a.user_id=p.user_id
    WHERE p.user_id=? AND p.id=? AND (?='' OR a.id=?) AND (?='' OR a.category=?) AND (?='' OR a.kind=?)
      AND (?='' OR a.status=?) AND (? IS NULL OR COALESCE(l.folder_id,'')=?)
      AND instr(lower(a.title),lower(?))>0
    ORDER BY a.updated_at DESC,a.id LIMIT ? OFFSET ?"#;

async fn rows(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    id: &str,
    q: &Filter,
    limit: i64,
    offset: i64,
) -> Result<Vec<Value>> {
    let folder = q.folder_id.as_deref().map(str::trim);
    let rows = sqlx::query(QUERY)
        .bind(user)
        .bind(project)
        .bind(id)
        .bind(id)
        .bind(q.category.trim())
        .bind(q.category.trim())
        .bind(q.media_type.trim())
        .bind(q.media_type.trim())
        .bind(q.status.trim())
        .bind(q.status.trim())
        .bind(folder)
        .bind(folder)
        .bind(q.q.trim())
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *db)
        .await?;
    let mut items = Vec::new();
    for row in rows {
        let s = |key: &str| row.try_get::<String, _>(key);
        let usages = row.try_get::<JsonValue, _>("usages")?.0;
        if !q.usage.is_empty()
            && !usages
                .as_array()
                .is_some_and(|list| list.iter().any(|v| *v == q.usage))
        {
            continue;
        }
        let payload = serde_json::from_str::<Value>(&s("payload")?).unwrap_or_default();
        let data = &payload["data"];
        let content = data["content"].as_str().unwrap_or("").trim();
        let mut preview: String = content.chars().take(240).collect();
        if content.len() > preview.len() {
            preview.push('…');
        }
        let asset = s("id")?;
        let mut item = json!({"id":asset,"title":s("title")?,"mediaType":s("kind")?,"category":s("category")?,
            "status":s("status")?,"primaryVersionId":s("primary_id")?,"versionCount":row.try_get::<i64,_>("versions")?,
            "usages":usages,"folderId":s("folder")?,"position":row.try_get::<i64,_>("position")?,
            "previewText":preview,"source":data["source"].as_str().unwrap_or(""),"durationMs":data["durationMs"].as_i64().unwrap_or(0),
            "updatedAt":s("modified")?});
        if let Some(key) = data["storageKey"].as_str().filter(|s| !s.is_empty()) {
            item["storageKey"] = json!(key);
        }
        if item["category"] == "character"
            && item["status"] != "archived"
            && item["primaryVersionId"] != ""
        {
            item["character"] = characters::card(db, user, project, &asset, None).await?;
        }
        items.push(item);
    }
    Ok(items)
}

pub async fn summary_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    asset: &str,
) -> Result<Value> {
    if asset.is_empty() {
        return Err(missing());
    }
    rows(db, user, project, asset, &Filter::default(), 1, 0)
        .await?
        .pop()
        .ok_or_else(missing)
}

pub async fn referenced_version_in(
    db: &mut SqliteConnection,
    user: &str,
    project: &str,
    asset: &str,
    version: &str,
) -> Result<Value> {
    let row:JsonValue=sqlx::query_scalar("SELECT json_object('id',v.id,'assetId',a.id,'version',v.version,'status',v.status,
        'definitionJson',COALESCE(v.definition_json,'{}'),'prompt',COALESCE(v.prompt,''),'note',COALESCE(v.note,''),
        'createdAt',v.created_at,'updatedAt',v.updated_at,'representations',
        (SELECT json_group_array(json_object('id',r.id,'resourceId',r.resource_id,'role',r.role,'mediaType',r.media_type))
            FROM asset_representations r JOIN resources m ON m.id=r.resource_id AND m.user_id=a.user_id AND m.status='ready'
            WHERE r.asset_version_id=v.id))
        FROM project_asset_links l JOIN projects p ON l.project_id=p.id JOIN assets a ON l.asset_id=a.id AND a.user_id=p.user_id
        JOIN asset_versions v ON v.asset_id=a.id WHERE p.user_id=? AND p.id=? AND a.id=? AND v.id=?")
        .bind(user).bind(project).bind(asset).bind(version).fetch_optional(db).await?.ok_or_else(missing)?;
    Ok(row.0)
}

pub async fn detail_in(db: &mut SqliteConnection, user: &str, project: &str) -> Result<Value> {
    context::owned(db, user, project).await?;
    let assets = rows(db, user, project, "", &Filter::default(), -1, 0).await?;
    let folders = folders::list(db, project).await?;
    let (candidates, _) = candidates::list(db, project, &Filter::default(), -1, 0).await?;
    Ok(json!({"assets":assets,"assetFolders":folders,"assetCandidates":candidates}))
}

pub async fn assets(pool: &SqlitePool, user: &str, project: &str, mut q: Filter) -> Result<Value> {
    let mut tx = pool.begin().await?;
    context::owned(&mut tx, user, project).await?;
    if q.page.is_none() && q.page_size.is_none() {
        let assets = rows(&mut tx, user, project, "", &q, -1, 0).await?;
        tx.commit().await?;
        return Ok(json!({"assets":assets}));
    }
    let (page, size, offset) = q.bounds(80, 40)?;
    q.usage.clear();
    let assets = rows(&mut tx, user, project, "", &q, size, offset).await?;
    let folder = q.folder_id.as_deref().map(str::trim);
    let total:i64=sqlx::query_scalar("SELECT COUNT(*) FROM project_asset_links l JOIN assets a ON a.id=l.asset_id
        WHERE a.user_id=? AND l.project_id=? AND (?='' OR a.category=?) AND (?='' OR a.kind=?) AND (?='' OR a.status=?)
        AND (? IS NULL OR COALESCE(l.folder_id,'')=?) AND instr(lower(a.title),lower(?))>0")
        .bind(user).bind(project).bind(q.category.trim()).bind(q.category.trim()).bind(q.media_type.trim()).bind(q.media_type.trim())
        .bind(q.status.trim()).bind(q.status.trim()).bind(folder).bind(folder).bind(q.q.trim()).fetch_one(&mut *tx).await?;
    let counts:Vec<(String,String,i64)>=sqlx::query_as(
        "SELECT COALESCE(a.category,'other'),COALESCE(l.folder_id,''),COUNT(*) FROM project_asset_links l
         JOIN assets a ON a.id=l.asset_id WHERE l.project_id=? AND a.user_id=? GROUP BY a.category,COALESCE(l.folder_id,'')")
        .bind(project).bind(user).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let mut categories = std::collections::BTreeMap::<String, i64>::new();
    let mut folders = std::collections::BTreeMap::<String, i64>::new();
    for (cat, folder, n) in counts {
        *categories.entry(cat).or_default() += n;
        *folders.entry(folder).or_default() += n;
    }
    Ok(
        json!({"assets":assets,"total":total,"page":page,"pageSize":size,"hasMore":offset.saturating_add(size)<total,
        "categoryCounts":categories,"folderCounts":folders}),
    )
}
