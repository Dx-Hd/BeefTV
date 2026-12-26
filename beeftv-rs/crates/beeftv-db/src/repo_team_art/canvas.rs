use super::*;
use crate::models::CanvasProjectRow;
use std::collections::{HashMap, HashSet};

/// Generic team writes can retain or clear a report. Only the verified delivery
/// transaction may originate one, including on copies, imports and restores.
pub fn validate_nodes(current: Option<&Value>, nodes: &Value) -> std::result::Result<(), DbError> {
    let mut prior = HashMap::new();
    for n in current.and_then(|v| v["nodes"].as_array()).into_iter().flatten() {
        if let Some(id) = n["id"].as_str() {
            prior
                .entry(id)
                .and_modify(|value| *value = None)
                .or_insert(Some(n));
        }
    }
    let cleared = json!({"schemaVersion":1,"status":"idle"});
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for n in nodes.as_array().into_iter().flatten() {
        if let Some(id) = n["id"].as_str()
            && !seen.insert(id)
        {
            duplicates.insert(id);
        }
    }
    for n in nodes.as_array().into_iter().flatten() {
        let state = &n["metadata"]["artCritique"];
        if state.is_null() || state == &cleared {
            continue;
        }
        let id = n["id"].as_str().unwrap_or("");
        if id.is_empty()
            || duplicates.contains(id)
            || !prior.get(id).is_some_and(|old| {
                old.is_some_and(|old| {
                    old["type"] == n["type"] && old["metadata"]["artCritique"] == *state
                })
            })
        {
            return Err(DbError::Conflict("团队美术批改报告只能由原操作核对后交付".into()));
        }
    }
    Ok(())
}

pub fn source(doc: &Value, node: &str, source: &str) -> Result<(String, String)> {
    let mut nodes = HashMap::new();
    let items = doc["nodes"]
        .as_array()
        .filter(|v| v.len() <= 10000)
        .ok_or(Error::Changed)?;
    for n in items {
        let id = n["id"].as_str().filter(|s| !s.is_empty()).ok_or(Error::Changed)?;
        if nodes.insert(id, n).is_some() {
            return Err(Error::Changed);
        }
    }
    if !nodes.get(node).is_some_and(|n| n["type"] == "ai-art-critique") {
        return Err(Error::Mode);
    }
    let edges = doc["connections"]
        .as_array()
        .filter(|v| v.len() <= 50000)
        .ok_or(Error::Changed)?;
    let mut inputs = edges
        .iter()
        .filter(|e| e["toNodeId"] == node)
        .filter_map(|e| nodes.get(e["fromNodeId"].as_str()?))
        .filter(|n| {
            n["type"] == "image"
                && ["storageKey", "content", "previewContent"]
                    .iter()
                    .any(|k| n["metadata"][*k].as_str().is_some_and(|s| !s.is_empty()))
        });
    let image = inputs.next().ok_or(Error::Mode)?;
    if image["id"] != source || inputs.next().is_some() {
        return Err(Error::Mode);
    }
    let id = image["metadata"]["storageKey"]
        .as_str()
        .and_then(|s| s.strip_prefix("resource:"))
        .filter(|s| valid(s, 36) && !s.contains(['/', '\\', ':']))
        .ok_or(Error::Mode)?;
    let title = image["title"]
        .as_str()
        .filter(|t| !t.is_empty())
        .unwrap_or("未命名图片");
    Ok((id.into(), title.into()))
}

pub(super) async fn read(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
) -> Result<(CanvasProjectRow, Value)> {
    let row = crate::repo_canvas::read_in(db, team, id)
        .await?
        .ok_or(Error::Missing)?;
    let doc = serde_json::from_str::<Value>(&row.payload_json).map_err(|_| Error::Changed)?;
    Ok((row, doc))
}

pub(super) async fn check_file(
    db: &mut SqliteConnection,
    team: &str,
    id: &str,
    key: &str,
    etag: &str,
    size: i64,
) -> Result<()> {
    let current = sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM resources WHERE user_id=?
        AND id=? AND kind='image' AND status='ready' AND object_key=? AND coalesce(e_tag,'')=? AND size=?)")
        .bind(team).bind(id).bind(key).bind(etag).bind(size).fetch_one(db).await?;
    if !current {
        return Err(Error::Changed);
    }
    Ok(())
}
