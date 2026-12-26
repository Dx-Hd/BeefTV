use super::*;

pub(super) fn empty() -> Value {
    json!({"rows":[],"referenceNodeIds":[],"visibleColumns":["shotNumber","durationSeconds","videoMotionPrompt","dialogue","assets"]})
}
fn populate(row: &mut Value, draft: &Value, update: bool) -> Result<()> {
    let mut fields = 0;
    for (key, value) in draft.as_object().ok_or_else(|| invalid("分镜行格式无效"))? {
        match key.as_str() {
            "rowId" if update => continue,
            "imageNodeId" | "videoNodeId" if update && value.is_string() => {}
            "durationSeconds" if value.as_f64().is_some_and(|v| (1.0..=60.0).contains(&v)) => {}
            "mustHave" | "optionalDetails"
                if value.as_array().is_some_and(|a| a.iter().all(Value::is_string)) => {}
            "plotDescription"
            | "dialogue"
            | "narrativeIntent"
            | "viewerPOV"
            | "performanceBlocking"
            | "shotSize"
            | "emotion"
            | "lightingAndAtmosphere"
            | "audioEffects"
            | "camera"
            | "motion"
            | "timeBeats"
            | "imageGenerationPrompt"
            | "videoMotionPrompt"
            | "continuityOut"
            | "negativePrompt"
                if value.is_string() => {}
            _ => return Err(invalid(&format!("分镜行字段 {key} 无效，时长应为 1 到 60 秒"))),
        }
        if value != &row[key] && matches!(key.as_str(), "imageGenerationPrompt" | "videoMotionPrompt") {
            row.as_object_mut()
                .unwrap()
                .remove(if key == "imageGenerationPrompt" {
                    "imagePromptTemplateVariables"
                } else {
                    "videoPromptTemplateVariables"
                });
        }
        row[key] = value.clone();
        fields += 1;
    }
    if fields == 0 {
        return Err(invalid("分镜行至少需要一个有效字段"));
    }
    Ok(())
}

fn push_rows(rows: &mut Vec<Value>, input: &Value) -> Result<Vec<Value>> {
    let mut created = Vec::new();
    for draft in input
        .as_array()
        .filter(|items| (1..=32).contains(&items.len()))
        .ok_or_else(|| invalid("每批应追加 1 至 32 行"))?
    {
        let mut row = json!({"id":id("shot"),"shotNumber":rows.len()+1,"durationSeconds":6,"plotDescription":"","dialogue":"","characters":[],
            "narrativeIntent":"","viewerPOV":"","performanceBlocking":"","shotSize":"","emotion":"","lightingAndAtmosphere":"",
            "audioEffects":"","camera":"","motion":"","timeBeats":"","imageGenerationPrompt":"","videoMotionPrompt":"",
            "mustHave":[],"optionalDetails":[],"continuityOut":"","negativePrompt":"","assetBindings":[],"status":"idle"});
        populate(&mut row, draft, false)?;
        created.push(json!({"id":row["id"],"shotNumber":row["shotNumber"]}));
        rows.push(row);
    }
    Ok(created)
}

fn connection(doc: &mut Value, from: &str, to: &str, row: &str, output: bool) -> Result<String> {
    let key = id("edge");
    let mut edge = json!({"id":key,"fromNodeId":from,"toNodeId":to,"storyboardRowId":row,
        "relation":if output{"storyboard-output"}else{"storyboard-asset-reference"}});
    if output {
        edge["fromHandleId"] = json!(format!("row:{row}"))
    }
    array(doc, "connections")?.push(edge);
    Ok(key)
}
fn prompt<'a>(row: &'a Value, key: &str) -> &'a str {
    let p = text(row, key);
    if p.is_empty() {
        text(row, "plotDescription")
    } else {
        p
    }
}
fn edit_rows(doc: &mut Value, script: &str, rows: &mut [Value], p: &Value) -> Result<Value> {
    let mut updated = Vec::new();
    let mut added = Vec::new();
    let mut deleted = Vec::new();
    let mut synced = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = HashSet::new();
    for patch in p["patches"]
        .as_array()
        .filter(|v| (1..=32).contains(&v.len()))
        .ok_or_else(|| invalid("每批应修改 1 至 32 行"))?
    {
        let shot = field(patch, "rowId")?;
        if !seen.insert(shot) {
            return Err(invalid("分镜行重复"));
        }
        let row = rows
            .iter_mut()
            .find(|r| r["id"] == shot)
            .ok_or_else(|| DbError::NotFound("分镜行不存在".into()))?;
        let old = row.clone();
        populate(row, patch, true)?;
        for (kind, k, prompt_key) in [
            ("image", "imageNodeId", "imageGenerationPrompt"),
            ("video", "videoNodeId", "videoMotionPrompt"),
        ] {
            let target = text(row, k).to_owned();
            if patch.get(k).is_some() {
                if !target.is_empty() && node(doc, &target)?["type"] != kind {
                    return Err(invalid("分镜绑定类型不匹配"));
                }
                let previous = text(&old, k);
                let mut existing = false;
                array(doc, "connections")?.retain(|e| {
                    if e["fromNodeId"] == script
                        && (e["storyboardRowId"] == shot || e["fromHandleId"] == format!("row:{shot}"))
                    {
                        if e["toNodeId"] == target {
                            existing = true
                        } else if e["toNodeId"] == previous {
                            deleted.push(e["id"].clone());
                            return false;
                        }
                    }
                    true
                });
                if target.is_empty() {
                    row.as_object_mut().unwrap().remove(k);
                } else if !existing {
                    added.push(connection(doc, script, &target, shot, true)?)
                }
            }
            if target.is_empty() || prompt(&old, prompt_key) == prompt(row, prompt_key) {
                continue;
            }
            let n = mutable(doc, &target)?;
            let m = metadata(n)?;
            let draft = if text(m, "composerContent").is_empty() {
                text(m, "prompt")
            } else {
                text(m, "composerContent")
            };
            let (prefix, body) = if draft.starts_with("参考资产：") {
                draft.split_once('\n').unwrap_or((draft, ""))
            } else {
                ("", draft)
            };
            if !body.trim().is_empty()
                && body.trim() != prompt(&old, prompt_key)
                && body.trim() != text(&old, "plotDescription")
                && body.trim() != prompt(row, prompt_key)
            {
                skipped.push(target);
                continue;
            }
            let next = prompt(row, prompt_key);
            m["composerContent"] = json!(format!("{prefix}\n{next}").trim());
            if ["content", "storageKey", "taskId", "assetId"]
                .iter()
                .all(|k| text(m, k).is_empty())
            {
                m["prompt"] = json!(next)
            }
            synced.push(target);
        }
        updated.push(json!({"id":shot,"shotNumber":row["shotNumber"]}));
    }
    Ok(
        json!({"updated":updated,"createdEdgeIds":added,"deletedEdgeIds":deleted,"syncedNodeIds":synced,"skippedNodeIds":skipped}),
    )
}

fn prepare(
    doc: &mut Value,
    script: &str,
    rows: &mut [Value],
    p: &Value,
    mut created: Vec<Value>,
) -> Result<Value> {
    let mut shots = Vec::new();
    let mut edges = Vec::new();
    let requested = p["rowIds"].as_array();
    if p.get("script").is_none() && p["image"].is_null() && p["video"].is_null() {
        return Err(invalid("已有分镜需指定要准备的首帧或视频节点"));
    }
    let script_node = node(doc, script)?;
    let top = script_node["position"]["y"].as_f64().unwrap_or_default();
    let left = doc["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| n["position"]["x"].as_f64().unwrap_or_default() + n["width"].as_f64().unwrap_or(360.0))
        .fold(0.0, f64::max)
        + 72.0;
    let selected = |id: &str| requested.is_none_or(|ids| ids.iter().any(|v| v == id));
    let refs = p["referenceNodeIds"].as_array().cloned().unwrap_or_default();
    for v in &refs {
        let r = v.as_str().ok_or_else(|| invalid("参考节点标识无效"))?;
        if node(doc, r)?["type"] != "image" {
            return Err(invalid("分镜参考必须为图片节点"));
        }
    }
    for row in rows.iter_mut().filter(|r| selected(text(r, "id"))) {
        let shot = field(row, "id")?.to_owned();
        let no = row["shotNumber"].to_string();
        for (kind, prompt_key, label) in [
            ("image", "imageGenerationPrompt", "首帧"),
            ("video", "videoMotionPrompt", "视频"),
        ] {
            let settings = &p[kind];
            if settings.is_null() {
                continue;
            }
            if ["prompt", "seconds", "count", "content"]
                .iter()
                .any(|key| settings.get(*key).is_some())
            {
                return Err(invalid("分镜提示词与时长由分镜行决定，每行生成一张首帧"));
            }
            let key = format!("{kind}NodeId");
            if !text(row, &key).is_empty() {
                return Err(DbError::Conflict("此分镜行已有绑定节点".into()));
            }
            let title = if text(settings, "title").is_empty() {
                format!("镜头 {no} · {label}")
            } else {
                text(settings, "title").replace("{n}", &no)
            };
            if doc["nodes"]
                .as_array()
                .is_some_and(|a| a.iter().any(|n| n["title"] == title))
            {
                return Err(invalid("分镜成品节点名称重复"));
            }
            let value = prompt(row, prompt_key);
            if value.is_empty() {
                return Err(invalid("分镜行缺少生成提示词"));
            }
            let output = append(doc, &title, kind, value)?;
            let target = text(&output, "id");
            let n = mutable(doc, target)?;
            let x = if kind == "video" && !p["image"].is_null() {
                left + 424.0
            } else {
                left
            };
            n["position"] = json!({"x":x,"y":top+shots.len() as f64*382.0});
            configure(n, kind, settings)?;
            let m = metadata(n)?;
            m["storyboardRowId"] = json!(shot);
            if kind == "image" {
                m["count"] = json!(1)
            } else {
                m["seconds"] = json!(row["durationSeconds"].to_string());
                if let Some(first) = row["imageNodeId"].as_str().filter(|s| !s.is_empty()) {
                    m["videoEditOperation"] = json!("image_to_video");
                    m["videoStartFrameNodeId"] = json!(first);
                    edges.push(connection(doc, first, target, &shot, false)?);
                } else {
                    m["videoEditOperation"] = json!("text_to_video")
                }
            }
            row[&key] = json!(target);
            edges.push(connection(doc, script, target, &shot, true)?);
            if kind == "image" {
                for source in &refs {
                    edges.push(connection(doc, source.as_str().unwrap(), target, &shot, false)?);
                }
            }
            created.push(output);
        }
        shots.push(
            json!({"rowId":shot,"imageNodeId":row["imageNodeId"],"videoNodeId":row["videoNodeId"]}),
        );
    }
    if shots.is_empty() || shots.len() > 8 || requested.is_some_and(|items| shots.len() != items.len()) {
        return Err(invalid("请选择 1 至 8 个存在且不重复的分镜行"));
    }
    Ok(json!({"scriptNodeId":script,"created":created,"createdEdgeIds":edges,"shots":shots}))
}

pub(super) fn apply(op: &str, doc: &mut Value, p: &Value) -> Result<Value> {
    let mut created = Vec::new();
    let script = if let Some(input) = p.get("script") {
        if op != "canvas.script.prepare" || p.get("nodeId").is_some() || p.get("rowIds").is_some() {
            return Err(invalid("新建分镜不能指定已有节点或镜头"));
        }
        let n = append(doc, field(input, "title")?, "script", "")?;
        created.push(n.clone());
        text(&n, "id").to_owned()
    } else {
        field(p, "nodeId")?.to_owned()
    };
    let n = mutable(doc, &script)?;
    if n["type"] != "script" {
        return Err(invalid("分镜行只能写入 script 节点"));
    }
    let board = &mut metadata(n)?["storyboard"];
    if board.is_null() {
        *board = empty()
    }
    let mut rows = board["rows"]
        .as_array()
        .cloned()
        .ok_or_else(|| invalid("分镜表损坏"))?;
    if let Some(input) = p.get("script") {
        push_rows(&mut rows, &input["rows"])?;
    }
    let mut out = match op {
        "canvas.script.rows.append" => json!({"created":push_rows(&mut rows,&p["rows"])?}),
        "canvas.script.row.update" => edit_rows(doc, &script, &mut rows, p)?,
        "canvas.script.row.remove" => {
            let ids = p["rowIds"]
                .as_array()
                .filter(|v| (1..=32).contains(&v.len()))
                .ok_or_else(|| invalid("每批应删除 1 至 32 行"))?;
            let count = rows.len();
            rows.retain(|r| !ids.contains(&r["id"]));
            if count - rows.len() != ids.len() {
                return Err(invalid("分镜行缺失或重复"));
            }
            for (i, row) in rows.iter_mut().enumerate() {
                row["shotNumber"] = json!(i + 1)
            }
            let mut deleted = Vec::new();
            array(doc, "connections")?.retain(|e| {
                if e["fromNodeId"] == script
                    && (ids.contains(&e["storyboardRowId"])
                        || ids.iter().any(|v| {
                            e["fromHandleId"] == format!("row:{}", v.as_str().unwrap_or_default())
                        }))
                {
                    deleted.push(e["id"].clone());
                    false
                } else {
                    true
                }
            });
            json!({"removed":ids.len(),"deletedEdgeIds":deleted})
        }
        "canvas.script.prepare" => prepare(doc, &script, &mut rows, p, created)?,
        _ => return Err(invalid("未知分镜操作")),
    };
    out["nodeId"] = json!(script);
    out["rowCount"] = json!(rows.len());
    let board = &mut metadata(mutable(doc, &script)?)?["storyboard"];
    board["rows"] = Value::Array(rows);
    if let Some(refs) = p.get("referenceNodeIds") {
        board["referenceNodeIds"] = refs.clone()
    }
    Ok(out)
}
