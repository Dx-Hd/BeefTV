//! Edits to the confirmed document. The caller retains ownership of its ID,
//! revision, workspace, project membership and transaction.
use crate::DbError;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Items {
    upsert: Vec<Value>,
    remove: Vec<String>,
    order: Option<Vec<String>>,
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Delta {
    nodes: Option<Items>,
    connections: Option<Items>,
    set: Map<String, Value>,
    unset: Vec<String>,
}
fn invalid() -> DbError {
    DbError::Invalid("画布增量无效，请核对字段、节点和连线标识".into())
}
fn item_id(row: &Value) -> Result<&str, DbError> {
    row.get("id")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.trim().is_empty()
                && s.trim() == *s
                && s.len() <= 1024
                && !s.chars().any(char::is_control)
        })
        .ok_or_else(invalid)
}
fn items(old: &mut Value, delta: Items) -> Result<(), DbError> {
    if delta.upsert.is_empty() && delta.remove.is_empty() && delta.order.is_none() {
        return Err(invalid());
    }
    let list = old.as_array_mut().ok_or_else(invalid)?;
    let mut positions = HashMap::with_capacity(list.len());
    for (index, v) in list.iter().enumerate() {
        if positions.insert(item_id(v)?.to_owned(), index).is_some() {
            return Err(invalid());
        }
    }
    let mut changed = HashSet::new();
    for id in &delta.remove {
        let Some(idx) = positions.remove(id) else {
            return Err(invalid());
        };
        changed.insert(id.clone());
        list[idx] = Value::Null;
    }
    for v in delta.upsert {
        let id = item_id(&v)?.to_owned();
        if !changed.insert(id.clone()) {
            return Err(invalid());
        }
        if let Some(&index) = positions.get(&id) {
            list[index] = v
        } else {
            positions.insert(id, list.len());
            list.push(v)
        }
    }
    if let Some(order) = delta.order {
        if order.len() != positions.len() {
            return Err(invalid());
        }
        let mut ordered = Vec::with_capacity(order.len());
        for id in order {
            let idx = positions.remove(&id).ok_or_else(invalid)?;
            ordered.push(list[idx].take());
        }
        *list = ordered;
    } else if !delta.remove.is_empty() {
        list.retain(|x| !x.is_null());
    }
    Ok(())
}

pub(crate) fn apply(doc: &mut Value, delta: Value, team: bool) -> Result<(), DbError> {
    let delta: Delta = serde_json::from_value(delta).map_err(|_| invalid())?;
    if delta.nodes.is_none()
        && delta.connections.is_none()
        && delta.set.is_empty()
        && delta.unset.is_empty()
    {
        return Err(invalid());
    }
    let fields = doc.as_object_mut().ok_or_else(invalid)?;
    let mut fields_seen = HashSet::new();
    for key in delta.set.keys().chain(&delta.unset) {
        if !fields_seen.insert(key) {
            return Err(invalid());
        }
        match key.as_str() {
            "title"
                if delta
                    .set
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty()) => {}
            "folderId" if !team => {}
            "canvasTitle" | "chatSessions" | "activeChatId" | "starterMode" | "appearance"
            | "backgroundMode" | "showImageInfo" | "directorScenes" | "timeline" => {}
            _ => return Err(invalid()),
        }
    }
    for k in delta.unset {
        if k == "folderId" {
            fields.insert(k, Value::Null);
        } else {
            fields.remove(&k);
        }
    }
    fields.extend(delta.set);
    let check_endpoints = delta.nodes.as_ref().is_some_and(|d| !d.remove.is_empty())
        || delta
            .connections
            .as_ref()
            .is_some_and(|d| !d.upsert.is_empty());
    if let Some(nodes) = delta.nodes {
        items(&mut doc["nodes"], nodes)?
    }
    if let Some(edges) = delta.connections {
        items(&mut doc["connections"], edges)?
    }
    if check_endpoints {
        let ids: HashSet<&str> = doc["nodes"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .map(item_id)
            .collect::<Result<_, _>>()?;
        for link in doc["connections"].as_array().ok_or_else(invalid)? {
            for key in ["fromNodeId", "toNodeId"] {
                if !link[key].as_str().is_some_and(|id| ids.contains(id)) {
                    return Err(invalid());
                }
            }
        }
    }
    Ok(())
}

// Keep a single ordinary JSON document for all readers, including Go. Small
// length changes otherwise shift every SQLite overflow page after the edit.
// Bounded JSON whitespace between blocks keeps the unchanged suffix in place.
// Document limits and snapshots are measured against the compact JSON.
pub(crate) fn encode(doc: &Value) -> Result<(String, usize), DbError> {
    if doc["nodes"].as_array().is_none_or(|v| v.len() < 64) {
        let value = doc.to_string();
        let size = value.len();
        return Ok((value, size));
    }
    let mut out = Vec::new();
    let mut padding = 0;
    out.push(b'{');
    for (index, (key, val)) in doc.as_object().ok_or_else(invalid)?.iter().enumerate() {
        if index > 0 {
            out.push(b',')
        }
        serde_json::to_writer(&mut out, key).map_err(|_| invalid())?;
        out.push(b':');
        let block = match key.as_str() {
            "nodes" => 8,
            "connections" => 64,
            _ => 0,
        };
        if block == 0 {
            serde_json::to_writer(&mut out, val).map_err(|_| invalid())?;
            continue;
        }
        let values = val.as_array().ok_or_else(invalid)?;
        out.push(b'[');
        let mut start = out.len();
        for (i, item) in values.iter().enumerate() {
            if i > 0 {
                out.push(b',')
            }
            serde_json::to_writer(&mut out, item).map_err(|_| invalid())?;
            if ((i + 1) % block == 0 || i + 1 == values.len()) && out.len() - start >= 4096 {
                let end = out.len().next_multiple_of(256);
                padding += end - out.len();
                out.resize(end, b' ');
                start = end;
            }
        }
        out.push(b']');
    }
    out.push(b'}');
    let len = out.len() - padding;
    Ok((String::from_utf8(out).map_err(|_| invalid())?, len))
}
