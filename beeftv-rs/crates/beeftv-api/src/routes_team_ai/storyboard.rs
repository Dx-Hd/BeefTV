use super::{
    ai, canvas,
    generation::{checked, digest, id, owned, stale, strict, string},
    member,
    prompts::{Plan, first, prepare},
};
use crate::{
    ApiResult, AppState, ok, routes_canvas_compat::notify_canvas_updated, team_generation as tasks,
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use beeftv_core::{AppError, Result};
use beeftv_db::models::TeamMemberRow;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(super) async fn view(
    s: &AppState,
    m: &TeamMemberRow,
    c: &Value,
) -> std::result::Result<Value, crate::ApiError> {
    let op = id(&c["operationId"], 128)?;
    let applied = ai::receipt(s.db.pool(), &m.team_id, &m.id, "storyboard", op)
        .await?
        .map(|r| r["result"]["appliedRevision"].clone())
        .unwrap_or_else(|| json!(0));
    Ok(
        json!({"operationId":op,"canvasId":c["canvasId"],"nodeId":c["nodeId"],"taskId":c["taskId"],
        "points":c["points"],"status":c["status"],"appliedRevision":applied}),
    )
}

fn ready(row: &Value) -> bool {
    row["charge"]["status"] == "settled"
        && row["taskStatus"] == "succeeded"
        && !string(&row["result"]["text"]).is_empty()
}
async fn lookup(s: &AppState, h: &HeaderMap, m: &TeamMemberRow, op: &str) -> Result<Value> {
    let row = tasks::lookup(s, h, op)
        .await?
        .ok_or_else(|| AppError::not_found("未找到分镜操作"))?;
    owned(&row, m, "storyboard")?;
    Ok(row)
}

pub(super) async fn status(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(op): Path<String>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true, false).await?;
    let row = lookup(&s, &h, &m, &op).await?;
    let receipt = view(&s, &m, &row["charge"]).await?;
    let recovery = if ready(&row) {
        "received"
    } else if row["charge"]["status"] == "refunded" {
        "not_sent"
    } else {
        match string(&row["taskStatus"]) {
            "running" => "sending",
            "queued" => "ready",
            _ => "unknown",
        }
    };
    let mut result = json!({"receipt":receipt,"taskStatus":row["taskStatus"],"progress":row["progress"],
        "recoveryState":recovery,"resultAvailable":ready(&row)});
    if ready(&row) {
        result["resultText"] = row["result"]["text"].clone();
    }
    Ok(ok(result))
}

fn malformed() -> AppError {
    AppError::bad_request("模型返回的分镜表不合要求，已保留原始结果")
}
fn list<'a>(item: &'a Value, field: &str, max: usize) -> Result<&'a [Value]> {
    if item[field].is_null() {
        return Ok(&[]);
    }
    item[field]
        .as_array()
        .filter(|a| a.len() <= max)
        .map(Vec::as_slice)
        .ok_or_else(malformed)
}

fn result_rows(text: &str, doc: &Value, plan: &Plan) -> Result<Value> {
    if text.len() > 2 * 1024 * 1024 {
        return Err(malformed());
    }
    let start = text.find('{').ok_or_else(malformed)?;
    let end = text
        .rfind('}')
        .filter(|n| *n > start)
        .ok_or_else(malformed)?;
    let parsed: Value = serde_json::from_str(&text[start..=end]).map_err(|_| malformed())?;
    let input = list(&parsed, "rows", 100)?;
    if input.is_empty() || (plan.count > 0 && input.len() != plan.count as usize) {
        return Err(malformed());
    }
    let mut people = HashMap::new();
    let mut assets = HashSet::new();
    for node in doc["nodes"].as_array().ok_or_else(stale)? {
        let meta = &node["metadata"];
        let key = string(&node["id"]);
        if meta["workflowKind"] == "character" && !string(&meta["characterAssetId"]).is_empty() {
            let mut name = string(&meta["characterName"]);
            if name.is_empty() {
                name = string(&node["title"]);
            }
            people.insert(
                name,
                json!({"characterName":name,"characterAssetId":meta["characterAssetId"],
                "characterVersionId":meta["characterVersionId"],"characterImageNodeId":key}),
            );
            assets.insert(key);
        } else if matches!(
            string(&node["type"]),
            "image" | "video" | "drawing" | "audio"
        ) && !first(meta, &["content", "storageKey", "assetId"]).is_empty()
            && !matches!(
                string(&meta["workflowKind"]),
                "shot" | "action_board" | "final"
            )
        {
            assets.insert(key);
        }
    }
    let mut rows = vec![];
    for (index, item) in input.iter().enumerate() {
        if !item.is_object() {
            return Err(malformed());
        }
        let duration = if item["durationSeconds"].is_null() {
            if plan.duration > 0 { plan.duration } else { 6 }
        } else {
            item["durationSeconds"]
                .as_i64()
                .or_else(|| string(&item["durationSeconds"]).parse().ok())
                .ok_or_else(malformed)?
        };
        if !(1..=60).contains(&duration) || (plan.duration > 0 && duration != plan.duration) {
            return Err(malformed());
        }
        let mut row = json!({"id":format!("shot-{}",Uuid::new_v4()),"shotNumber":index+1,"durationSeconds":duration,"status":"idle"});
        for key in [
            "plotDescription",
            "dialogue",
            "narrativeIntent",
            "viewerPOV",
            "performanceBlocking",
            "shotSize",
            "emotion",
            "lightingAndAtmosphere",
            "audioEffects",
            "camera",
            "motion",
            "timeBeats",
            "imageGenerationPrompt",
            "videoMotionPrompt",
            "continuityOut",
            "negativePrompt",
        ] {
            row[key] = if item[key].is_null() {
                json!("")
            } else {
                json!(
                    item[key]
                        .as_str()
                        .filter(|t| t.len() <= 20000)
                        .ok_or_else(malformed)?
                )
            };
        }
        if first(
            &row,
            &[
                "plotDescription",
                "dialogue",
                "imageGenerationPrompt",
                "videoMotionPrompt",
                "narrativeIntent",
            ],
        )
        .is_empty()
        {
            return Err(malformed());
        }
        for key in ["mustHave", "optionalDetails"] {
            let values = list(item, key, 50)?;
            if values
                .iter()
                .any(|v| v.as_str().is_none_or(|s| s.len() > 20000))
            {
                return Err(malformed());
            }
            row[key] = json!(values);
        }
        let mut characters = vec![];
        for v in list(item, "characters", 100)? {
            let name = if v.is_string() {
                string(v)
            } else {
                string(&v["characterName"])
            };
            if name.is_empty() || name.len() > 240 {
                return Err(malformed());
            }
            characters.push(
                people
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| json!({"characterName":name})),
            );
        }
        row["characters"] = Value::Array(characters);
        let mut bindings = vec![];
        let mut seen = HashSet::new();
        for v in list(item, "assetBindings", 100)? {
            let key = string(&v["nodeId"]);
            let role = string(&v["role"]);
            if assets.contains(key)
                && seen.insert(key)
                && matches!(
                    role,
                    "character"
                        | "environment"
                        | "wardrobe"
                        | "prop"
                        | "weapon"
                        | "style"
                        | "motion"
                        | "audio"
                )
            {
                bindings.push(json!({"nodeId":key,"role":role,"priority":v["priority"].as_i64().unwrap_or(0).clamp(0,100)}));
            }
        }
        row["assetBindings"] = Value::Array(bindings);
        rows.push(row);
    }
    Ok(Value::Array(rows))
}

fn replace(doc: &mut Value, key: &str, rows: Value) -> Result<()> {
    let node = doc["nodes"]
        .as_array_mut()
        .and_then(|nodes| {
            nodes
                .iter_mut()
                .find(|n| n["id"] == key && n["type"] == "script")
        })
        .ok_or_else(stale)?;
    let board = &mut node["metadata"]["storyboard"];
    if !board.is_null() && !board.is_object() {
        return Err(stale());
    }
    let old: HashSet<String> = board["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["id"].as_str().map(str::to_owned))
        .collect();
    board["rows"] = rows;
    if let Some(edges) = doc["connections"].as_array_mut() {
        edges.retain(|edge| {
            !["from", "to"].iter().any(|direction| {
                edge[format!("{direction}NodeId")] == key
                    && (old.contains(string(&edge["storyboardRowId"]))
                        || string(&edge[format!("{direction}HandleId")])
                            .strip_prefix("row:")
                            .is_some_and(|row| old.contains(row)))
            })
        });
    }
    Ok(())
}

pub(super) async fn apply(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(op): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true, false).await?;
    strict(&body, &["canvasRevision"])?;
    let revision = checked(&body["canvasRevision"])?;
    let status = lookup(&s, &h, &m, &op).await?;
    let c = &status["charge"];
    let mut receipt = view(&s, &m, c).await?;
    if receipt["appliedRevision"] != 0 {
        return Ok(ok(json!({"receipt":receipt,"replayed":true})));
    }
    if !ready(&status) {
        return Err(AppError::conflict("分镜结果仍在处理或尚未完成结算").into());
    }
    let target = id(&c["nodeId"], 80)?;
    let (mut row, mut doc) = canvas(&s, &m, id(&c["canvasId"], 80)?).await?;
    if row.revision != revision {
        return Err(stale().into());
    }
    let plan = prepare(&s, &m, &row, &doc, target, id(&c["modelKey"], 320)?).await?;
    if status["metadata"]["contextHash"] != plan.context
        || status["metadata"]["rowsHash"] != plan.rows
    {
        return Err(stale().into());
    }
    let text = string(&status["result"]["text"]);
    let rows = result_rows(text, &doc, &plan)?;
    replace(&mut doc, target, rows)?;
    doc.as_object_mut().ok_or_else(stale)?.remove("revision");
    row.payload_json = doc.to_string();
    receipt["appliedRevision"] = json!(revision + 1);
    let hash = digest(&json!([c["taskId"], target, text]));
    let saved = ai::commit_edit(
        s.db.pool(),
        row.clone(),
        ai::Edit {
            member: &m.id,
            scope: "storyboard",
            operation_id: &op,
            operation: "storyboard.apply",
            hash: &hash,
            result: receipt,
        },
    )
    .await?;
    if saved["replayed"] == false {
        row.revision += 1;
        notify_canvas_updated(&row);
    }
    Ok(ok(
        json!({"receipt":saved["result"],"replayed":saved["replayed"]}),
    ))
}
