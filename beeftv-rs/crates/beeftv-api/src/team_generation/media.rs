use super::*;
use beeftv_db::repo_team_projects;
use beeftv_domain::pricing::{self, Target};
use std::collections::HashSet;
use uuid::Uuid;

pub(super) fn node<'a>(doc: &'a Value, id: &str) -> Result<&'a Value> {
    let mut matches = doc["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["id"] == id);
    let n = matches.next().ok_or_else(invalid)?;
    if matches.next().is_some() || !n["metadata"].is_object() {
        return Err(invalid());
    }
    Ok(n)
}

pub(super) async fn resource(
    s: &AppState,
    c: &CanvasProjectRow,
    storage: &str,
    kind: &str,
) -> Result<beeftv_db::models::ResourceRow> {
    let id = storage
        .strip_prefix("resource:")
        .filter(|k| !k.is_empty())
        .ok_or_else(invalid)?;
    repo::get_resource(s.db.pool(), &c.user_id, id)
        .await
        .map_err(AppError::internal)?
        .filter(|r| {
            r.kind == kind && r.status == "ready" && r.mime_type.starts_with(&format!("{kind}/"))
        })
        .ok_or_else(|| AppError::forbidden("引用素材不存在、尚未就绪或不属于当前团队"))
}

struct Context<'a> {
    s: &'a AppState,
    member: &'a TeamMemberRow,
    c: &'a CanvasProjectRow,
    doc: Value,
    models: Value,
}
fn parameters(kind: &str, meta: &Value) -> Result<Target> {
    let names: &[&str] = match kind {
        "image" => &["size", "quality", "transparentBackground"],
        "audio" => &[
            "audioVoice",
            "audioFormat",
            "audioSpeed",
            "audioPitch",
            "audioVolume",
        ],
        "video" => &["size", "seconds", "vquality", "generateAudio", "watermark"],
        _ => return Err(invalid()),
    };
    let mut t = Target {
        model_key: value(meta, "model").to_owned(),
        kind: kind.into(),
        ..Default::default()
    };
    for k in names {
        let param = match &meta[*k] {
            Value::Null => continue,
            Value::String(s) => s.trim().to_owned(),
            v if v.is_boolean() || v.is_number() => v.to_string(),
            _ => return Err(invalid()),
        };
        if !param.is_empty() {
            t.parameters.insert(k.to_string(), param);
        }
    }
    if kind == "video"
        && !matches!(
            t.parameters.get("generateAudio").map(String::as_str),
            Some("true" | "false")
        )
    {
        return Err(invalid());
    }
    Ok(t)
}

fn input_for(t: &Target, refs: &[Value], instructions: &str) -> Value {
    let mut config = json!({"count":1});
    for (k, v) in &t.parameters {
        let field = match k.as_str() {
            "seconds" => "videoSeconds",
            "generateAudio" => "videoGenerateAudio",
            "watermark" => "videoWatermark",
            _ => k,
        };
        config[field] = json!(v);
    }
    let mut extra = json!(t.parameters);
    if !instructions.is_empty() {
        extra["audioInstructions"] = json!(instructions)
    }
    for k in ["transparentBackground", "generateAudio", "watermark"] {
        if !extra[k].is_null() {
            extra[k] = json!(extra[k] == "true");
        }
    }
    let mut input = json!({"config":config,"extra":extra});
    for (kind, name) in [
        ("image", "referenceImages"),
        ("video", "referenceVideos"),
        ("audio", "referenceAudios"),
    ] {
        input[name] = Value::Array(refs.iter().filter(|r| r["kind"] == kind).cloned().collect())
    }
    input
}

fn references<'a>(doc: &'a Value, id: &str, req: &Value, mask: &str) -> Result<Vec<&'a Value>> {
    let mut ids = vec![];
    if let Some(list) = req.get("referenceNodeIds") {
        for v in list.as_array().ok_or_else(invalid)? {
            ids.push(v.as_str().ok_or_else(invalid)?);
        }
    } else {
        for edge in doc["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["toNodeId"] == id)
        {
            let from = key(edge, "fromNodeId")?;
            // 表格输出线只说明结果属于哪一行。必须核对来源节点，不能让伪造的
            // relation 跳过真实素材的归属、计价或角色版本校验。
            let table = match edge["relation"].as_str() {
                Some("storyboard-output") => Some("script"),
                Some("batch-output") => Some("batch-table"),
                // 手动接出的镜头线和动作板只有行端口，整理分镜时保留原线。
                None if edge["relation"].is_null()
                    && value(edge, "fromHandleId")
                        .strip_prefix("row:")
                        .is_some_and(|row| !row.is_empty()) =>
                {
                    Some("script")
                }
                _ => None,
            };
            if let Some(expected) = table {
                let source = node(doc, from)?;
                let data = &source["metadata"];
                if source["type"] != expected
                    || from == mask
                    || data["workflowKind"] == "character"
                    || data.get("teamGenerationAssetId").is_some()
                    || (!data["storageKey"].is_null() && data["storageKey"] != "")
                {
                    return Err(invalid());
                }
                continue;
            }
            if from != mask {
                ids.push(from)
            }
        }
    }
    if !mask.is_empty() {
        ids.push(mask)
    }
    if ids.len() > 50
        || ids.iter().any(|k| *k == id || k.is_empty())
        || ids.iter().collect::<HashSet<_>>().len() != ids.len()
    {
        return Err(invalid());
    }
    let mut sources = ids
        .into_iter()
        .map(|key| node(doc, key))
        .collect::<Result<Vec<_>>>()?;
    // 与团队编辑器的引用槽位一致，同类按入线顺序，角色图排在普通图后。
    // 蒙版独立传递，视频显式指定的帧位与顺序由 video_plan 应用。
    sources.sort_by_key(|n| {
        (
            n["id"] == mask,
            n["metadata"]["workflowKind"] == "character",
        )
    });
    Ok(sources)
}

async fn validate_asset(ctx: &Context<'_>, data: &Value, kind: &str) -> Result<()> {
    if data.get("teamGenerationAssetId").is_none() {
        return Ok(());
    }
    let id = key(data, "teamGenerationAssetId")?;
    let asset = repo::get_asset(ctx.s.db.pool(), &ctx.c.user_id, id)
        .await
        .map_err(AppError::internal)?
        .filter(|a| a.kind == kind && a.status != "archived" && data["assetId"] == id)
        .ok_or_else(stale)?;
    let payload: Value = serde_json::from_str(&asset.payload_json).map_err(|_| stale())?;
    let field = if kind == "text" {
        "content"
    } else {
        "storageKey"
    };
    if payload["data"][field] != data[field]
        || data["teamGenerationAssetRevision"]
            != beeftv_core::password::sha256_hex(&asset.payload_json)
    {
        return Err(stale());
    }
    Ok(())
}

fn video_plan(
    meta: &Value,
    characters: bool,
    refs: &mut Vec<Value>,
    target: &mut Target,
    q: &mut Value,
) -> Result<()> {
    let order: Vec<String> = match meta.get("videoReferenceOrder") {
        None | Some(Value::Null) => vec![],
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| invalid())?,
    };
    if order.iter().collect::<HashSet<_>>().len() != order.len()
        || order
            .iter()
            .any(|id| !refs.iter().any(|r| r["nodeId"] == *id))
    {
        return Err(invalid());
    }
    let fields = [
        ("videoStartFrameNodeId", "first"),
        ("videoEndFrameNodeId", "last"),
        ("videoMiddleFrameNodeId", "middle"),
    ];
    let roles = fields
        .iter()
        .filter(|(k, _)| !value(meta, k).is_empty())
        .copied()
        .collect::<Vec<_>>();
    let first = value(meta, "videoStartFrameNodeId");
    let advanced = roles.iter().any(|(_, role)| *role != "first")
        || (!first.is_empty() && characters)
        || !meta["videoReferenceOrder"].is_null()
        || !meta["videoMiddleFrameTime"].is_null()
        || meta["videoEditOperation"] == "reference_to_video";
    if !advanced && roles.is_empty() {
        return Ok(());
    }
    let mut sorted = Vec::new();
    let mut sources = refs.iter().collect::<Vec<_>>();
    sources.sort_by_key(|r| {
        order
            .iter()
            .position(|id| r["nodeId"] == *id)
            .unwrap_or_else(|| {
                order.len()
                    + match value(r, "kind") {
                        "image" => 0,
                        "video" => 1,
                        _ => 2,
                    }
            })
    });
    let mut hits = 0;
    for src in sources {
        let mut selected = false;
        for (name, role) in &roles {
            if src["nodeId"] == meta[*name] {
                if src["kind"] != "image" {
                    return Err(invalid());
                }
                let mut frame = src.clone();
                frame["role"] = json!(format!("{role}_frame"));
                sorted.push(frame);
                hits += 1;
                selected = true;
            }
        }
        if !selected {
            sorted.push(src.clone())
        }
    }
    if hits != roles.len() {
        return Err(invalid());
    }
    target.reference_images = sorted.iter().filter(|r| r["kind"] == "image").count() as i64;
    *refs = sorted;
    let role_names = roles.iter().map(|(_, r)| *r).collect::<Vec<_>>().join(",");
    let operation = if !advanced {
        "image_to_video"
    } else {
        value(meta, "videoEditOperation")
    };
    if !matches!(operation, "image_to_video" | "reference_to_video")
        || roles.is_empty() && operation != "reference_to_video"
    {
        return Err(invalid());
    }
    target
        .parameters
        .insert("videoFrameRoles".into(), role_names.clone());
    target
        .parameters
        .insert("videoFrameOperation".into(), operation.into());
    if !advanced {
        q["firstFrameNodeId"] = json!(first);
        return Ok(());
    }
    let mut plan = json!({"operation":operation,"frameRoles":role_names,"references":refs});
    if !value(meta, "videoMiddleFrameNodeId").is_empty() {
        let time = meta["videoMiddleFrameTime"]
            .as_f64()
            .filter(|v| {
                *v > 0.0
                    && *v
                        < target
                            .parameters
                            .get("seconds")
                            .and_then(|s| s.parse::<f64>().ok())
                            .unwrap_or(0.0)
            })
            .ok_or_else(invalid)?;
        plan["middleFrameTime"] = json!(time);
    } else if !meta["videoMiddleFrameTime"].is_null() {
        return Err(invalid());
    }
    if characters {
        let mut unique = HashSet::new();
        q["referenceNodeIds"] = json!(
            refs.iter()
                .map(|r| value(r, "nodeId"))
                .filter(|id| unique.insert(*id))
                .collect::<Vec<_>>()
        );
    }
    q["videoFramePlan"] = plan;
    Ok(())
}

async fn prepare(ctx: &Context<'_>, item: &Value) -> Result<(Order, Value)> {
    let id = key(item, "nodeId")?;
    let n = node(&ctx.doc, id)?;
    let meta = &n["metadata"];
    let kind = value(n, "type");
    if matches!(value(meta, "taskStatus"), "running" | "queued")
        || meta["status"] == "loading"
        || meta["workflowKind"] == "character"
        || !value(meta, "storageKey").is_empty()
    {
        return Err(AppError::conflict("请选择空闲的生成目标节点"));
    }
    let mut target = parameters(kind, meta)?;
    let selected = model(&ctx.models, &target.model_key, kind)?;
    let mask = match &meta["imageMaskNodeId"] {
        Value::Null => "",
        Value::String(id) if id.is_empty() => "",
        _ => key(meta, "imageMaskNodeId")?,
    };
    if !mask.is_empty() && kind != "image" {
        return Err(invalid());
    }
    target.has_mask = !mask.is_empty();
    let mut q = json!({"canvasId":ctx.c.id,"nodeId":id,"canvasRevision":ctx.c.revision,"configRevision":selected["configRevision"]});
    let raw = ["prompt", "composerContent", "teamGenerationPromptInput"]
        .into_iter()
        .map(|k| value(meta, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let (mut prompt, skills) = crate::routes_team_ai::skills(ctx.s, ctx.member, raw).await?;
    let mut instructions = value(meta, "audioInstructions").to_owned();
    let mut refs = vec![];
    let mut evidence = vec![];
    let mut ids = vec![];
    let mut characters = false;
    for source in references(&ctx.doc, id, item, mask)? {
        let from = key(source, "id")?;
        let data = &source["metadata"];
        if matches!(value(data, "taskStatus"), "running" | "queued") {
            return Err(stale());
        }
        let mut ty = value(source, "type");
        let mut storage = value(data, "storageKey").to_owned();
        if from == mask && (ty != "image" || data["workflowKind"] == "character") {
            return Err(invalid());
        }
        validate_asset(ctx, data, ty).await?;
        if data["workflowKind"] == "character" {
            characters = true;
            let version = data
                .get("characterVersionId")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty());
            let details = repo_team_projects::character(
                ctx.s.db.pool(),
                &ctx.c.user_id,
                &ctx.c.id,
                &ctx.c.project_id,
                key(data, "characterAssetId")?,
                version,
            )
            .await
            .map_err(|_| stale())?;
            let card = &details["character"];
            evidence.push(card.clone());
            if kind == "audio" {
                if q.get("audioCharacter").is_some() {
                    return Err(invalid());
                }
                let voice = &card["voice"]["profile"];
                let sample = value(voice, "sampleResourceId");
                let voice_key = if sample.is_empty() {
                    key(voice, "voiceKey")?
                } else {
                    "auto"
                };
                if voice_key.starts_with("sample:") {
                    return Err(stale());
                }
                target
                    .parameters
                    .insert("audioVoice".into(), voice_key.to_owned());
                instructions = value(&card["voice"], "instructions").to_owned();
                q["audioCharacter"] = json!({"nodeId":from,"usesSample":!sample.is_empty()});
                if sample.is_empty() {
                    ids.push(from.to_owned());
                    continue;
                }
                storage = format!("resource:{sample}");
                ty = "audio";
            } else {
                prompt.push_str(&format!(
                    "\n角色 {} {}",
                    value(&details["asset"], "title"),
                    card["definition"]
                ));
                let reps = card["representations"].as_array().ok_or_else(stale)?;
                let requested = value(data, "characterRepresentationId");
                let rep = if !requested.is_empty() {
                    Some(
                        reps.iter()
                            .find(|r| r["id"] == requested)
                            .ok_or_else(stale)?,
                    )
                } else {
                    reps.iter()
                        .find(|r| r["role"] == "primary")
                        .or_else(|| reps.first())
                };
                let rep = rep.ok_or_else(stale)?;
                storage = format!("resource:{}", key(rep, "resourceId")?);
                ty = "image";
            }
        } else if ty == "drawing" {
            let drawing = repo_team_projects::drawings::drawing(
                ctx.s.db.pool(),
                &ctx.c.user_id,
                &ctx.c.id,
                key(data, "drawingId")?,
            )
            .await
            .map_err(|_| stale())?;
            if data["drawingRevision"] != drawing["revision"] {
                return Err(stale());
            }
            storage = format!("resource:{}", key(&drawing["render"], "resourceId")?);
            ty = "image";
        } else if ty == "media-conversion" && data["mediaConversion"]["status"] == "completed" {
            ty = "image";
        } else if ty == "text" {
            let content = value(data, "content");
            if content.is_empty() {
                return Err(invalid());
            }
            if !prompt.is_empty() {
                prompt.push('\n')
            }
            prompt.push_str(content);
            evidence.push(json!([from, content]));
            continue;
        }
        let res = resource(ctx.s, ctx.c, &storage, ty).await?;
        let mut role = "reference".to_owned();
        if from == mask {
            if !res.mime_type.eq_ignore_ascii_case("image/png") {
                return Err(invalid());
            }
            role = "mask".into();
            q["maskNodeId"] = json!(mask);
        } else {
            ids.push(from.to_owned());
            match ty {
                "image" => target.reference_images += 1,
                "video" => target.reference_videos += 1,
                "audio" => target.reference_audios += 1,
                _ => return Err(invalid()),
            }
        }
        evidence.push(json!([from, res.id, res.etag, res.size, res.updated_at]));
        refs.push(json!({"nodeId":from,"kind":ty,"storageKey":storage,"role":role}));
    }
    if prompt.trim().is_empty() || prompt.len() > 1_048_576 {
        return Err(invalid());
    }
    target.text = prompt.clone();
    if !ids.is_empty() {
        q["referenceNodeIds"] = json!(ids)
    }
    if kind == "video" {
        video_plan(meta, characters, &mut refs, &mut target, &mut q)?;
    }
    if !evidence.is_empty() || !skills.is_empty() {
        q["effectivePrompt"] = json!(prompt);
        q["promptFingerprint"] =
            json!(hash(&json!([prompt, evidence, refs, skills, instructions])));
    }
    let (rate, mut price) = pricing::quote(&ctx.s.db, &target).await?;
    if price["rateRevision"] != selected["rateRevision"] {
        return Err(stale());
    }
    q["pricing"] = price.clone();
    q["pricing"]
        .as_object_mut()
        .unwrap()
        .retain(|k, _| !k.starts_with("apiCost") && k != "imageReferenceKey");
    price["mediaReferenceSnapshot"] = json!(json!(refs).to_string());
    if kind == "image" && target.reference_images > 0 {
        price["imageReferenceKey"] = json!(format!(
            "{}:{}",
            target.reference_images,
            hash(&json!(refs))
        ));
    }
    let mut input = input_for(&target, &refs, &instructions);
    if selected["modelKey"]
        .as_str()
        .is_some_and(|m| m.starts_with("beeftv::"))
    {
        input["orderedReferences"] = json!(refs);
    }
    if let Some(v) = q["videoFramePlan"].get("middleFrameTime") {
        input["extra"]["middleFrameTime"] = v.clone()
    }
    beeftv_db::repo_team_ai::bind_skills(&mut input, &prompt, &skills);
    let task = make_task(ctx.s, ctx.c, selected, &prompt, input)?;
    Ok((
        Order {
            node: id.into(),
            copy_of: None,
            pricing: price,
            setting: rate.key().into(),
            config_revision: selected["configRevision"].as_i64().ok_or_else(stale)?,
            task,
            bind: true,
            held: false,
        },
        q,
    ))
}

pub(super) async fn process(
    s: &AppState,
    h: &HeaderMap,
    body: Value,
    confirm: bool,
    batch: bool,
    scene: &str,
) -> Result<Value> {
    let m = actor(s, h, true).await?;
    if scene == "media" {
        let mut keys = vec!["canvasId"];
        if batch {
            keys.push("items")
        } else {
            keys.push("nodeId")
        }
        if confirm {
            keys.extend(["operationId", "canvasRevision"]);
            if !batch {
                keys.extend([
                    "configRevision",
                    "rateRevision",
                    "emotionSourceSha256",
                    "promptFingerprint",
                ])
            }
        }
        strict(&body, &keys)?;
    }
    let op = if confirm {
        key(&body, "operationId")?
    } else {
        ""
    };
    let digest = hash(&body);
    if confirm && let Some(out) = replay(s, &m, op, &digest, scene, batch).await? {
        return Ok(out);
    }
    let c = canvas(s, &m, &body, confirm).await?;
    let doc = serde_json::from_str(&c.payload_json).map_err(|_| stale())?;
    let ctx = Context {
        s,
        member: &m,
        c: &c,
        doc,
        models: crate::routes_pricing::catalog(s)
            .await?
            .team_models(&s.db, false)
            .await?,
    };
    let requests = if batch {
        body["items"]
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(invalid)?
    } else {
        std::slice::from_ref(&body)
    };
    if requests.is_empty() || requests.len() > 24 {
        return Err(invalid());
    }
    let mut items = vec![];
    let mut summary = vec![];
    let mut seen = HashSet::new();
    let mut total = 0_i64;
    for req in requests {
        let count = if batch {
            strict(
                req,
                if confirm {
                    &[
                        "nodeId",
                        "count",
                        "configRevision",
                        "rateRevision",
                        "promptFingerprint",
                    ]
                } else {
                    &["nodeId", "count"]
                },
            )?;
            req["count"]
                .as_u64()
                .filter(|v| (1..=24).contains(v))
                .ok_or_else(invalid)? as usize
        } else {
            1
        };
        if items.len() + count > 24 || !seen.insert(key(req, "nodeId")?) {
            return Err(invalid());
        }
        let (order, q) = prepare(&ctx, req).await?;
        if confirm
            && (req["configRevision"] != q["configRevision"]
                || req["rateRevision"] != q["pricing"]["rateRevision"]
                || req["promptFingerprint"] != q["promptFingerprint"]
                || req["emotionSourceSha256"] != q["emotionSourceSha256"]
                || (scene == "workflow" && req["points"] != q["pricing"]["points"]))
        {
            return Err(stale());
        }
        if !batch && !confirm {
            return Ok(q);
        }
        total += q["pricing"]["points"].as_i64().ok_or_else(invalid)? * count as i64;
        summary.push(json!({"quote":q,"count":count}));
        for i in 0..count {
            let mut copy = order.clone();
            if i > 0 {
                copy.copy_of = Some(order.node.clone());
                copy.node = Uuid::new_v4().to_string()
            }
            items.push(copy);
        }
    }
    if !confirm {
        return Ok(
            json!({"canvasId":c.id,"canvasRevision":c.revision,"items":summary,"totalTasks":items.len(),"totalPoints":total}),
        );
    }
    commit(
        s,
        Submission {
            canvas: c,
            member: m.id,
            operation: op.into(),
            digest,
            scene: scene.into(),
            hosted: s.security.require_auth,
            batch,
            items,
        },
    )
    .await
}
