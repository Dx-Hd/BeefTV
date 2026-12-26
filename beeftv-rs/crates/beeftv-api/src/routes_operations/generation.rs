use super::*;
use beeftv_core::model_config;
use beeftv_domain::pricing::{self, Target};
use chrono::Utc;
use std::collections::HashSet;

fn models(s: &AppState) -> Result<Value> {
    let mut stored = model_config::load(s.db.data_dir())?;
    crate::routes_connection::project_catalog(s.db.data_dir(), &mut stored.config)?;
    let mut channels = Vec::new();
    for ch in stored.config["channels"].as_array().into_iter().flatten() {
        let channel = text(ch, "id");
        if channel.is_empty() || ch["enabled"] == false {
            continue;
        }
        let profiles = ch["modelProfiles"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        for raw in ch["models"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(profiles.iter())
        {
            let name = raw
                .as_str()
                .or_else(|| raw["model"].as_str())
                .or_else(|| raw["id"].as_str())
                .unwrap_or_default()
                .trim();
            if name.is_empty() || !seen.insert(name) {
                continue;
            }
            let profile = profiles.iter().find(|v| v["model"] == name).unwrap_or(raw);
            if profile["enabled"] == false || profile["available"] == false {
                continue;
            }
            let key = format!("{channel}::{name}");
            let kind = text(profile, "capability");
            let display = if text(profile, "displayName").is_empty() {
                name
            } else {
                text(profile, "displayName")
            };
            let mut entry = json!({"id":name,"modelKey":key,"displayName":display,"capability":kind,
                "protocol":profile["protocol"],"capabilityConfig":profile["capabilityConfig"]});
            for k in [
                "pricing",
                "capabilities",
                "maxReferences",
                "description",
                "supportedParameters",
            ] {
                if let Some(v) = profile.get(k) {
                    entry[k] = v.clone()
                }
            }
            list.push(entry);
        }
        if !list.is_empty() {
            channels.push(json!({"id":channel,"channelId":channel,"name":ch["name"],"models":list}));
        }
    }
    Ok(queries::sanitized(
        json!({"source":"system","revision":stored.revision,"modelConfigRevision":stored.revision,"models":[],"channels":channels,
        "defaultModels":{"image":stored.config["imageModel"],"video":stored.config["videoModel"],"audio":stored.config["audioModel"]}}),
    ))
}

fn resolve<'a>(catalog: &'a Value, model: &str, kind: &str) -> Result<&'a Value> {
    let mut matches = catalog["channels"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|ch| ch["models"].as_array().into_iter().flatten())
        .filter(|m| {
            (m["modelKey"] == model || m["id"] == model)
                && (text(m, "capability").is_empty() || m["capability"] == kind)
        });
    let item = matches
        .next()
        .ok_or_else(|| issue(400, "invalid_model", "所选模型不可用或能力不匹配"))?;
    if matches.next().is_some() {
        return Err(issue(400, "ambiguous_model", "请指定包含渠道的完整模型键"));
    }
    Ok(item)
}

pub(super) async fn validate_models(s: &AppState, p: &Value) -> Result<()> {
    let mut targets = Vec::new();
    for item in std::iter::once(p).chain(p["nodes"].as_array().into_iter().flatten()) {
        if let Some(model) = item["patch"]["model"].as_str() {
            targets.push((model, text(item, "kind")))
        }
    }
    for kind in ["image", "video"] {
        if let Some(model) = p[kind]["model"].as_str() {
            targets.push((model, kind))
        }
    }
    if !targets.is_empty() {
        let catalog = models(s)?;
        for (model, kind) in targets {
            resolve(&catalog, model, kind)?;
        }
    }
    Ok(())
}

pub(super) async fn inspect(s: &AppState, op: &str, p: &Value) -> Result<Value> {
    if op == "generation.estimate" {
        let targets: Vec<Target> = serde_json::from_value(p["targets"].clone())
            .map_err(|_| AppError::bad_request("估价目标格式错误"))?;
        return Ok(pricing::estimate(&s.db, &targets, false).await?);
    }
    let mut response = models(s)?;
    let mut kinds = p["capabilities"].as_array().cloned().unwrap_or_default();
    if let Some(kind) = p.get("capability") {
        if !kinds.is_empty() {
            return Err(issue(400, "invalid_capability", "请选择一种能力筛选方式"));
        }
        kinds.push(kind.clone());
    }
    if !kinds.is_empty()
        && let Some(channels) = response["channels"].as_array_mut()
    {
        for ch in channels.iter_mut() {
            if let Some(items) = ch["models"].as_array_mut() {
                items.retain(|m| kinds.contains(&m["capability"]))
            }
        }
        channels.retain(|c| c["models"].as_array().is_some_and(|items| !items.is_empty()));
    }
    Ok(response)
}

fn selected(node: &Value) -> &str {
    let m = &node["metadata"];
    ["model", "modelKey", "selectedModel"]
        .iter()
        .map(|k| text(m, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}
fn parameters(node: &Value) -> Value {
    let mut params = json!({});
    for key in [
        "count",
        "size",
        "quality",
        "seconds",
        "vquality",
        "generateAudio",
        "videoEditOperation",
        "videoFrameRoles",
        "audioFormat",
        "audioVoice",
        "audioSpeed",
        "audioVolume",
        "audioPitch",
        "audioInstructions",
        "transparentBackground",
        "watermark",
    ] {
        let raw = &node["metadata"][key];
        if raw.is_string() || raw.is_number() || raw.is_boolean() {
            params[key] = json!(raw.as_str().map(str::to_owned).unwrap_or_else(|| raw.to_string()))
        }
    }
    params
}

fn targets(
    doc: &Value,
    ids: &[Value],
    catalog: &Value,
    kind: &str,
    maximum: usize,
) -> Result<Vec<Value>> {
    if ids.is_empty() || ids.len() > maximum {
        return Err(issue(400, "invalid_batch", "生成目标数量无效"));
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for id in ids {
        let id = id
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::bad_request("节点标识无效"))?;
        if !seen.insert(id) {
            return Err(issue(400, "invalid_batch", "不能重复提交同一节点"));
        }
        let n = canvas::node(doc, id)?;
        let actual = text(n, "type");
        if !matches!(actual, "image" | "video" | "audio") || (!kind.is_empty() && actual != kind) {
            return Err(issue(400, "node_kind_mismatch", "目标节点与生成类型不匹配"));
        }
        let chosen = selected(n);
        let model = resolve(
            catalog,
            if chosen.is_empty() {
                text(&catalog["defaultModels"], actual)
            } else {
                chosen
            },
            actual,
        )?;
        let meta = &n["metadata"];
        let mut prompt = if text(meta, "composerContent").is_empty() {
            text(meta, "prompt").to_owned()
        } else {
            text(meta, "composerContent").to_owned()
        };
        let mut references = Vec::new();
        for e in doc["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["toNodeId"] == id)
        {
            let from = text(e, "fromNodeId");
            let linked = canvas::node(doc, from)?;
            match text(linked, "type") {
                "text" => {
                    let part = text(&linked["metadata"], "content");
                    if !part.is_empty() {
                        prompt = format!("{part}\n{prompt}").trim().to_owned();
                    }
                }
                "image" | "video" | "audio" if !references.contains(&from) => references.push(from),
                _ => {}
            }
        }
        if prompt.is_empty() && references.is_empty() {
            return Err(issue(400, "missing_prompt", "生成目标没有可用的提示词或参考素材"));
        }
        let params = parameters(n);
        let mut quote = json!({"modelKey":model["modelKey"],"kind":actual,"parameters":params});
        if actual == "audio" {
            quote["text"] = json!(prompt)
        }
        for (key, media) in [
            ("referenceImages", "image"),
            ("referenceVideos", "video"),
            ("referenceAudios", "audio"),
        ] {
            quote[key] = json!(
                references
                    .iter()
                    .filter(|id| canvas::node(doc, id).is_ok_and(|n| n["type"] == media))
                    .count()
            );
        }
        result.push(json!({"nodeId":id,"title":n["title"],"kind":actual,"modelKey":model["modelKey"],"model":model["displayName"],
            "prompt":prompt,"parameters":params,"referenceNodeIds":references,"estimateTarget":quote}));
    }
    Ok(result)
}

async fn quote(s: &AppState, targets: &mut [Value]) -> Result<Value> {
    let input: Vec<Target> = targets
        .iter()
        .map(|t| serde_json::from_value(t["estimateTarget"].clone()))
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| AppError::bad_request("请检查生成参数"))?;
    let estimate = pricing::estimate(&s.db, &input, false).await?;
    for (idx, item) in targets.iter_mut().enumerate() {
        item.as_object_mut().unwrap().remove("estimateTarget");
        item["estimate"] = estimate["items"][idx].clone()
    }
    Ok(estimate["summary"].clone())
}

async fn snapshot(s: &AppState, p: &Value) -> Result<Value> {
    let canvas = queries::canvas_row(s, required(p, "canvasId")?).await?;
    let doc = canvas_row_to_frontend_project(&canvas);
    let catalog = models(s)?;
    let mut batch = targets(
        &doc,
        p["nodeIds"].as_array().map(Vec::as_slice).unwrap_or_default(),
        &catalog,
        text(p, "kind"),
        8,
    )?;
    if batch.iter().any(|v| v["modelKey"] != batch[0]["modelKey"]) {
        return Err(issue(400, "mixed_model", "请按同一模型分批提议生成"));
    }
    let estimate = quote(s, &mut batch).await?;
    let mut result = json!({"canvasId":canvas.id,"canvasRevision":canvas.revision,"modelConfigRevision":catalog["revision"],
        "model":batch[0]["model"],"modelKey":batch[0]["modelKey"],"kind":batch[0]["kind"],"nodeIds":p["nodeIds"],"targets":batch,
        "targetViews":batch,"estimate":estimate,"source":{"canvasId":canvas.id,"canvasRevision":canvas.revision,"modelConfigRevision":catalog["revision"]}});
    if let Some(ids) = p["productionNodeIds"].as_array().filter(|v| !v.is_empty()) {
        if p["nodeIds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| !ids.contains(id))
        {
            return Err(issue(400, "generation_scope_mismatch", "制作计划应包含当前批次"));
        }
        let mut all = targets(&doc, ids, &catalog, "", 24)?;
        let estimate = quote(s, &mut all).await?;
        result["productionNodeIds"] = json!(ids);
        result["targetViews"] = json!(all);
        result["production"] = json!({"nodeIds":ids,"targets":all,"estimate":estimate});
    }
    Ok(result)
}

pub(super) async fn propose(s: &AppState, a: &Actor, op: &Operation, p: &Value) -> Result<Value> {
    let mut proposal = snapshot(s, p).await?;
    let id = if !op.id.is_empty() && a.approval == "auto" {
        sha256_hex(&format!("{}:{}:{}", op.user, op.client, op.id))
    } else {
        Uuid::new_v4().to_string()
    };
    let now = Utc::now().to_rfc3339();
    proposal["proposalId"] = json!(id);
    proposal["orderId"] = json!(id);
    proposal["approvalMode"] = json!(a.approval);
    proposal["status"] = json!("pending");
    proposal["callerKind"] = json!(a.kind);
    proposal["callerClient"] = json!(a.label);
    proposal["clientId"] = json!(a.id);
    proposal["sourceTurnId"] = json!(a.turn);
    proposal["note"] = json!(text(p, "note"));
    proposal["createdAt"] = json!(now);
    proposal["updatedAt"] = json!(now);
    if !a.read_only {
        if !op.id.is_empty() {
            proposal["requestHash"] = json!(op.hash)
        }
        proposal = db::propose(s.db.pool(), op, &proposal).await?;
        proposal["order"] = proposal.clone();
        proposal["nextAction"] = json!({"operation":if a.approval=="ask"{"owner-approval"}else{"canvas.generation.submit"},
            "approval":if a.approval=="ask"{"owner-required"}else{"external-client"},
            "proposalId":id,"params":{"canvasId":p["canvasId"],"nodeIds":p["nodeIds"],"kind":proposal["kind"],"proposalId":id,
            "expectedRevision":proposal["canvasRevision"],"expectedModelConfigRevision":proposal["modelConfigRevision"]}});
    }
    Ok(proposal)
}

async fn execute_order(
    s: &AppState,
    op: &Operation,
    order: &Value,
    by: &str,
    regenerate: bool,
) -> Result<Value> {
    if order["status"] == "submitted" {
        if regenerate && order["regenerate"] != true {
            return Err(issue(409, "generation_scope_mismatch", "原单并非重做授权"));
        }
        return Ok(
            db::submit_order(s.db.pool(), op, order, by, regenerate, vec![], None)
                .await?
                .0,
        );
    }
    if order["status"] != "pending" {
        return Err(issue(409, "generation_order_expired", "生成单已失效"));
    }
    let fresh = snapshot(s, order).await?;
    for field in [
        "canvasRevision",
        "modelConfigRevision",
        "targets",
        "estimate",
        "production",
    ] {
        if fresh[field] != order[field] {
            return Err(issue(
                409,
                "generation_snapshot_changed",
                "画布、模型、参考或报价已变化，请重新核对生成单",
            ));
        }
    }
    let canvas = queries::canvas_row(s, text(order, "canvasId")).await?;
    let jobs = build_jobs(
        s,
        order,
        &canvas,
        order["targets"]
            .as_array()
            .ok_or_else(|| AppError::conflict("生成单目标无效"))?,
    )
    .await?;
    let (response, row) = db::submit_order(s.db.pool(), op, order, by, regenerate, jobs, None)
        .await
        .map_err(db_error)?;
    if let Some(row) = row {
        notify_canvas_updated(&row);
        s.worker.notify();
    }
    Ok(response)
}

async fn build_jobs(
    s: &AppState,
    order: &Value,
    canvas: &CanvasProjectRow,
    batch: &[Value],
) -> Result<Vec<(String, repo::CreateTaskInput)>> {
    let doc = canvas_row_to_frontend_project(canvas);
    let mut jobs = Vec::new();
    for target in batch {
        let node = required(target, "nodeId")?;
        let kind = required(target, "kind")?;
        let (channel, model) = required(target, "modelKey")?
            .split_once("::")
            .ok_or_else(|| AppError::bad_request("模型渠道无效"))?;
        let mut config = target["parameters"].clone();
        config["model"] = json!(model);
        config["channelId"] = json!(channel);
        config["creationModelRevision"] = order["modelConfigRevision"].clone();
        if channel == "beeftv" {
            config["credentialRef"] = json!("beeftv")
        }
        if let Some(seconds) = config.get("seconds") {
            config["videoSeconds"] = seconds.clone()
        }
        let client_id = format!("proposal:{}:{node}", text(order, "proposalId"));
        let mut input = json!({"mode":kind,"prompt":target["prompt"],"config":config,
            "referenceImages":[],"referenceVideos":[],"referenceAudios":[],
            "metadata":{"canvasId":canvas.id,"projectId":canvas.id,"nodeId":node,"sourceNodeId":node,"outputNodeIds":[node],
                "clientOperationId":client_id,"proposalId":order["proposalId"],"sourceTurnId":order["sourceTurnId"]}});
        for source in target["referenceNodeIds"].as_array().into_iter().flatten() {
            let source = source
                .as_str()
                .ok_or_else(|| AppError::bad_request("参考节点错误"))?;
            let n = canvas::node(&doc, source)?;
            let rid = text(&n["metadata"], "storageKey")
                .strip_prefix("resource:")
                .ok_or_else(|| AppError::conflict("参考节点尚未完成"))?;
            let r = queries::ready(s, rid).await?;
            let field = match r.kind.as_str() {
                "video" => "referenceVideos",
                "image" => "referenceImages",
                "audio" => "referenceAudios",
                _ => return Err(AppError::bad_request("参考素材类型不支持").into()),
            };
            if n["type"] != r.kind {
                return Err(AppError::conflict("参考节点与素材类型不一致").into());
            }
            input[field]
                .as_array_mut()
                .unwrap()
                .push(json!({"nodeId":source,"resourceId":rid,"storageKey":format!("resource:{rid}")}));
        }
        let task_type = format!("canvas_{kind}");
        beeftv_tasks::worker::bind_managed_task(s.db.data_dir(), &task_type, model, &mut input)?;
        jobs.push((
            node.to_owned(),
            repo::CreateTaskInput {
                project_id: canvas.id.clone(),
                task_type,
                client_operation_id: Some(client_id),
                prompt: text(target, "prompt").into(),
                operation: format!("generate.{kind}"),
                provider: channel.into(),
                model: model.into(),
                input_json: input.to_string(),
            },
        ));
    }
    Ok(jobs)
}

pub(crate) async fn next_batch(
    s: &AppState,
    proposal: &str,
    turn: &str,
    canvas: &str,
    continuation: &str,
) -> Result<Value> {
    let order = db::order(s.db.pool(), &s.workspace_id, proposal).await?;
    if turn.is_empty()
        || order["sourceTurnId"] != turn
        || order["canvasId"] != canvas
        || order["status"] != "submitted"
    {
        return Err(issue(
            403,
            "generation_scope_mismatch",
            "此制作计划尚未由用户授权",
        ));
    }
    let response = |order: &Value, added: &[Value], complete: bool, waiting: bool| {
        json!({"orderId":proposal,"proposalId":proposal,
        "order":order,"taskIds":added,"complete":complete,"waiting":waiting})
    };
    let accepted = order["submittedNodeIds"]
        .as_array()
        .ok_or_else(|| AppError::conflict("原单缺少已提交节点"))?;
    let tasks = order["taskIds"]
        .as_array()
        .filter(|v| v.len() == accepted.len())
        .ok_or_else(|| AppError::conflict("原单任务数量与已提交目标不一致"))?;
    let planned = order["productionNodeIds"].as_array().unwrap_or(accepted);
    if accepted.len() >= planned.len() {
        return Ok(response(&order, &[], true, false));
    }
    let row = queries::canvas_row(s, canvas).await?;
    let doc = canvas_row_to_frontend_project(&row);
    for (node, task) in accepted.iter().zip(tasks) {
        let tid = task.as_str().unwrap_or_default();
        let t = repo::get_task(s.db.pool(), &s.workspace_id, tid)
            .await?
            .ok_or_else(|| AppError::conflict("原单任务缺失，停止自动续作"))?;
        if matches!(t.status.as_str(), "failed" | "cancelled") {
            return Ok(response(&order, &[], true, false));
        }
        if t.status != "succeeded" {
            return Ok(response(&order, &[], false, true));
        }
        let target = canvas::node(&doc, node.as_str().unwrap_or_default())?;
        let result: Value = serde_json::from_str(&t.result_json).map_err(AppError::internal)?;
        let rid = text(&result["outputs"][0], "resourceId");
        if target["metadata"]["taskId"] != tid
            || rid.is_empty()
            || target["metadata"]["storageKey"] != format!("resource:{rid}")
        {
            return Err(AppError::conflict("原任务结果与画布不一致，停止自动续作").into());
        }
    }
    let catalog = models(s)?;
    if order["modelConfigRevision"] != catalog["revision"] {
        return Err(AppError::conflict("模型已变化，请重新确认制作计划").into());
    }
    let remaining = planned
        .iter()
        .filter(|id| !accepted.contains(id))
        .cloned()
        .collect::<Vec<_>>();
    let mut batch = targets(&doc, &remaining, &catalog, "", 24)?;
    quote(s, &mut batch).await?;
    for current in &batch {
        if !order["targetViews"]
            .as_array()
            .is_some_and(|items| items.contains(current))
        {
            return Err(issue(
                409,
                "production_changed",
                "目标配置、提示词或报价已改变，请重新确认",
            ));
        }
    }
    batch.retain(|item| {
        item["referenceNodeIds"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|id| !remaining.contains(id))
    });
    if batch.is_empty() {
        return Err(AppError::conflict("制作依赖存在循环，停止自动续作").into());
    }
    batch.truncate(8);
    let jobs = build_jobs(s, &order, &row, &batch).await?;
    let key = Operation {
        user: s.workspace_id.clone(),
        op: "canvas.generation.continue".into(),
        id: format!("continue:{proposal}:{}", accepted.len()),
        actor: "manual".into(),
        client: "ui".into(),
        label: "ui".into(),
        turn: turn.to_owned(),
        hash: sha256_hex(&json!(batch).to_string()),
    };
    let (out, changed) = db::submit_order(
        s.db.pool(),
        &key,
        &order,
        "owner",
        false,
        jobs,
        Some((continuation, row.revision)),
    )
    .await?;
    if let Some(changed) = changed {
        notify_canvas_updated(&changed);
        s.worker.notify();
    }
    let latest = &out["result"]["order"];
    let all = latest["taskIds"]
        .as_array()
        .ok_or_else(|| AppError::conflict("续作缺少任务清单"))?;
    Ok(response(
        latest,
        all.get(accepted.len()..).unwrap_or_default(),
        all.len() >= planned.len(),
        true,
    ))
}

pub(crate) async fn approve(s: &AppState, proposal: &str, turn: &str, canvas: &str) -> Result<Value> {
    let order = db::order(s.db.pool(), &s.workspace_id, proposal).await?;
    if (!turn.is_empty() && order["sourceTurnId"] != turn)
        || (!canvas.is_empty() && order["canvasId"] != canvas)
    {
        return Err(issue(
            403,
            "generation_scope_mismatch",
            "生成单不属于本轮或当前画布",
        ));
    }
    let op = Operation {
        user: s.workspace_id.clone(),
        op: "canvas.generation.submit".into(),
        id: format!("approve:{proposal}"),
        actor: "manual".into(),
        client: "ui".into(),
        label: "ui".into(),
        turn: text(&order, "sourceTurnId").into(),
        hash: sha256_hex(proposal),
    };
    let result = execute_order(s, &op, &order, "owner", order["regenerate"] == true).await?;
    Ok(result["result"].clone())
}

pub(super) async fn submit(s: &AppState, actor: &Actor, op: &Operation, p: &Value) -> Result<Value> {
    if actor.kind == "manual" {
        return Err(issue(
            403,
            "production_authorization_required",
            "请通过人工确认流程批准生成单",
        ));
    }
    let mut id = text(p, "proposalId").to_owned();
    if id.is_empty() {
        id = text(p, "orderId").to_owned()
    }
    if !text(p, "orderId").is_empty() && p["orderId"] != id {
        return Err(issue(400, "invalid_params", "生成单标识不一致"));
    }
    if actor.approval == "caller"
        && (p["expectedRevision"].as_i64().is_none_or(|r| r < 1)
            || p["expectedModelConfigRevision"].as_i64().is_none_or(|r| r < 0))
    {
        return Err(issue(
            400,
            "generation_snapshot_required",
            "请提供生成提议的画布及模型版本",
        ));
    }
    if id.is_empty() && actor.approval == "auto" {
        let proposal = propose(s, actor, op, p).await?;
        id = text(&proposal, "proposalId").into();
    }
    if id.is_empty() {
        return Err(issue(
            403,
            "generation_approval_required",
            "请先提出生成单并核对费用",
        ));
    }
    let order = db::order(s.db.pool(), &s.workspace_id, &id).await?;
    if order["clientId"] != actor.id
        || order["sourceTurnId"] != actor.turn
        || order["canvasId"] != p["canvasId"]
        || order["nodeIds"] != p["nodeIds"]
        || (p.get("kind").is_some() && p["kind"] != order["kind"])
    {
        return Err(issue(
            403,
            "generation_scope_mismatch",
            "生成单与目标或审批身份不一致",
        ));
    }
    if p.get("expectedRevision")
        .is_some_and(|v| v != &order["canvasRevision"])
        || p.get("expectedModelConfigRevision")
            .is_some_and(|v| v != &order["modelConfigRevision"])
    {
        return Err(issue(409, "generation_snapshot_changed", "生成单版本不一致"));
    }
    if actor.approval == "ask" && order["status"] != "submitted" {
        if actor.kind == "external" && op.op == "canvas.generation.regenerate" {
            let current = snapshot(s, &order).await?;
            if ["canvasRevision", "modelConfigRevision", "targets", "estimate"]
                .iter()
                .any(|k| current[*k] != order[*k])
            {
                return Err(issue(
                    409,
                    "generation_snapshot_changed",
                    "画布、模型或费用已变化，请重新提议",
                ));
            }
            return Ok(db::request_regeneration(s.db.pool(), op, &order).await?);
        }
        return Err(issue(
            403,
            "generation_approval_required",
            "此生成单须由用户批准，客户端不能自行确认",
        ));
    }
    execute_order(
        s,
        op,
        &order,
        "external-client",
        op.op == "canvas.generation.regenerate",
    )
    .await
}
