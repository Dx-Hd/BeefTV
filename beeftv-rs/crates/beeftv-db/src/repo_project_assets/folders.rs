use super::*;
use std::collections::HashSet;

pub(super) async fn list(db: &mut SqliteConnection, project: &str) -> Result<Vec<Value>> {
    let rows:Vec<JsonValue>=sqlx::query_scalar(
        "SELECT json_object('id',id,'projectId',project_id,'parentId',COALESCE(parent_id,''),'name',name,
            'style',COALESCE(style,'glass'),'theme',COALESCE(theme,'aurora'),'position',COALESCE(position,0),
            'createdAt',created_at,'updatedAt',updated_at) FROM project_asset_folders
            WHERE project_id=? ORDER BY parent_id,position,created_at,id")
        .bind(project).fetch_all(db).await?;
    Ok(rows.into_iter().map(|v| v.0).collect())
}

pub async fn folders(pool: &SqlitePool, user: &str, project: &str) -> Result<Value> {
    let mut tx = pool.begin().await?;
    context::owned(&mut tx, user, project).await?;
    let rows = list(&mut tx, project).await?;
    tx.commit().await?;
    Ok(json!({"folders":rows}))
}

fn validate_move(rows: &[Value], id: &str, parent: &str) -> Result<()> {
    let mut depth = 0;
    let mut seen = HashSet::new();
    let mut ancestor = parent;
    while !ancestor.is_empty() {
        if ancestor == id || !seen.insert(ancestor) {
            return Err(invalid("文件夹不能移入自身或其子目录"));
        }
        let item = rows
            .iter()
            .find(|v| v["id"] == ancestor)
            .ok_or_else(|| invalid("父文件夹不属于当前项目"))?;
        ancestor = string(item, "parentId")?;
        depth += 1;
    }
    let mut descendants = vec![(id, 1)];
    while let Some((current, height)) = descendants.pop() {
        if depth + height > 8 {
            return Err(invalid("文件夹层级不能超过 8 层"));
        }
        for row in rows.iter().filter(|v| v["parentId"] == current) {
            descendants.push((string(row, "id")?, height + 1));
        }
    }
    Ok(())
}

pub async fn mutate_folder(
    pool: &SqlitePool,
    user: &str,
    project: &str,
    id: Option<&str>,
    body: Option<Value>,
) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    context::active(&mut tx, user, project).await?;
    let rows = list(&mut tx, project).await?;
    let prior = if let Some(id) = id {
        rows.iter().find(|r| r["id"] == id).ok_or_else(missing)?
    } else {
        &Value::Null
    };
    let key = id.map(str::to_owned).unwrap_or_else(uid);
    let result = if let Some(body) = body {
        if !body.is_object() {
            return Err(invalid("文件夹信息无效"));
        }
        let field = |k: &str| string(if body.get(k).is_some() { &body } else { prior }, k);
        let name = field("name")?;
        let parent = field("parentId")?;
        let style = match field("style")? {
            "" => "glass",
            s @ ("glass" | "stacked" | "midnight" | "paper" | "cinema" | "compact") => s,
            _ => return Err(invalid("不支持的文件夹样式")),
        };
        let theme = match field("theme")? {
            "" => "aurora",
            s @ ("aurora" | "obsidian" | "ember" | "pearl") => s,
            _ => return Err(invalid("不支持的文件夹主题")),
        };
        if name.is_empty() || name.chars().count() > 60 {
            return Err(invalid("文件夹名称须为 1 至 60 个字符"));
        }
        validate_move(&rows, &key, parent)?;
        let normalized = name.to_lowercase();
        let mut pos = 0;
        for row in rows
            .iter()
            .filter(|r| r["parentId"] == parent && r["id"] != key)
        {
            if string(row, "name")?.to_lowercase() == normalized {
                return Err(conflict("同级目录已存在同名文件夹"));
            }
            pos = pos.max(row["position"].as_i64().unwrap_or_default() + 1);
        }
        if prior["parentId"] == parent {
            pos = prior["position"].as_i64().unwrap_or_default();
        }
        let now = stamp();
        let created = prior["createdAt"].as_str().unwrap_or(&now);
        sqlx::query("INSERT INTO project_asset_folders(id,project_id,parent_id,name,name_key,style,theme,position,created_at,updated_at)
            VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,name_key=excluded.name_key,
            parent_id=excluded.parent_id,style=excluded.style,theme=excluded.theme,position=excluded.position,updated_at=excluded.updated_at
            WHERE project_asset_folders.project_id=excluded.project_id")
            .bind(&key).bind(project).bind(parent).bind(name).bind(normalized).bind(style).bind(theme).bind(pos).bind(created)
            .bind(&now).execute(&mut *tx).await?;
        json!({"folder":{"id":key,"projectId":project,"parentId":parent,"name":name,"style":style,"theme":theme,
            "position":pos,"createdAt":created,"updatedAt":now}})
    } else {
        if id.is_none() {
            return Err(missing());
        }
        if rows.iter().any(|r|r["parentId"]==key)||sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT 1 FROM project_asset_links WHERE project_id=? AND folder_id=?)")
            .bind(project).bind(&key).fetch_one(&mut *tx).await?{
            return Err(conflict("文件夹仍有子文件夹或素材，不能删除"));
        }
        sqlx::query("DELETE FROM project_asset_folders WHERE id=? AND project_id=?")
            .bind(&key)
            .bind(project)
            .execute(&mut *tx)
            .await?;
        json!({"id":key})
    };
    context::touch(&mut tx, user, project).await?;
    tx.commit().await?;
    Ok(result)
}
