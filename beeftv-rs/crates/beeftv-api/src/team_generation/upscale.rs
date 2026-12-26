//! 超分的报价绑定原文件字节、三节点连线、具体费率和成员。每个输出有独立回执。
use super::*;
use beeftv_core::connection;
use beeftv_domain::pricing;
use beeftv_media::{ffmpeg, probe};
use beeftv_tasks::worker::team_media;
use media::{node, resource};

const TYPES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "video/mp4",
    "video/webm",
];

async fn inspect(
    s: &AppState,
    r: &beeftv_db::models::ResourceRow,
) -> Result<(i64, i64, i64, String)> {
    if !TYPES.contains(&r.mime_type.as_str()) {
        return Err(invalid());
    }
    let bytes = team_media::source(&s.db, &s.storage, r).await?;
    let sha = hex::encode(Sha256::digest(&bytes));
    let (w, h, duration) = if r.kind == "image" {
        let mime = r.mime_type.clone();
        tokio::task::spawn_blocking(move || {
            let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .map_err(|_| invalid())?;
            if reader.format().map(|v| v.to_mime_type()) != Some(&mime) {
                return Err(invalid());
            }
            let (w, h) = reader.into_dimensions().map_err(|_| invalid())?;
            Ok::<_, AppError>((i64::from(w), i64::from(h), 0))
        })
        .await
        .map_err(AppError::internal)??
    } else {
        let temp =
            s.db.data_dir()
                .join(format!("upscale-{}.tmp", uuid::Uuid::new_v4()));
        tokio::fs::write(&temp, &bytes)
            .await
            .map_err(AppError::internal)?;
        let probe = probe::probe_video(&temp).await;
        let _ = tokio::fs::remove_file(temp).await;
        let v = probe.map_err(|_| invalid())?;
        if !v.has_video || !(1..=300000).contains(&v.duration_ms) {
            return Err(invalid());
        }
        (i64::from(v.width), i64::from(v.height), v.duration_ms)
    };
    if !(1..=32768).contains(&w) || !(1..=32768).contains(&h) {
        return Err(invalid());
    }
    Ok((w, h, duration, sha))
}

async fn prepare(
    s: &AppState,
    c: &CanvasProjectRow,
    doc: &Value,
    member: &str,
    item: &Value,
    rates: &Value,
) -> Result<(Order, Value)> {
    let processor = key(item, "processorNodeId")?;
    let from = key(item, "sourceNodeId")?;
    let out = key(item, "outputNodeId")?;
    let src = node(doc, from)?;
    let target = node(doc, out)?;
    let op = node(doc, processor)?;
    let kind = value(src, "type");
    let sets = &op["metadata"]["upscale"];
    let edges = doc["connections"].as_array().ok_or_else(invalid)?;
    let link = |a: &str, b: &str| {
        edges
            .iter()
            .filter(|e| e["fromNodeId"] == a && e["toNodeId"] == b)
            .count()
            == 1
    };
    if from == out
        || op["type"] != "upscale"
        || !matches!(kind, "image" | "video")
        || target["type"] != kind
        || sets["channelId"] != "beeftv"
        || !link(from, processor)
        || !link(processor, out)
        || edges
            .iter()
            .any(|e| e["toNodeId"] == out && e["fromNodeId"] != processor)
        || matches!(value(&src["metadata"], "status"), "loading" | "error")
        || [
            "content",
            "storageKey",
            "taskId",
            "taskClientOperationId",
            "generationSubmissionState",
        ]
        .iter()
        .any(|f| !value(&target["metadata"], f).is_empty())
        || !matches!(value(&sets[kind], "enhancementStrength"), "" | "low")
    {
        return Err(invalid());
    }
    let r = resource(s, c, value(&src["metadata"], "storageKey"), kind).await?;
    let (w, h, duration, sha) = inspect(s, &r).await?;
    let spec = &sets[kind];
    let id = pricing::upscale_model_id(value(spec, "model")).ok_or_else(invalid)?;
    let fmt = if kind == "image" {
        value(spec, "outputFormat")
    } else {
        "mp4"
    };
    let tier = rates["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| {
            p["mediaType"] == kind
                && p["mode"] == spec["mode"]
                && p["model"] == spec["model"]
                && p["outputFormat"] == fmt
                && p["scale"] == sets["scale"]
                && p["maxSourcePixels"].as_i64().is_some_and(|n| n >= w * h)
        })
        .min_by_key(|p| p["maxSourcePixels"].as_i64())
        .ok_or_else(|| AppError::bad_request("该超分模式、尺寸或格式没有适用费率"))?;
    let amount = |field: &str| -> Result<i64> {
        let n = tier[field].as_i64().ok_or_else(invalid)?;
        Ok(if kind == "image" {
            n
        } else {
            (n * duration + 999) / 1000
        })
    };
    let mut p = tier.clone();
    p.as_object_mut().unwrap().remove("apiCostMicros");
    p["sourceWidth"] = json!(w);
    p["sourceHeight"] = json!(h);
    p["durationMs"] = json!(duration);
    p["rateRevision"] = rates["revision"].clone();
    p["points"] = json!(amount("pointsPerUnit")?);
    let model = format!("beeftv::{id}");
    let mut q = json!({"canvasId":c.id,"canvasRevision":c.revision,"processorNodeId":processor,"sourceNodeId":from,"outputNodeId":out,
        "modelKey":model,"pricing":p});
    q["quoteHash"] = json!(hash(&json!([c.user_id, member, q, sha, r.id])));
    p["kind"] = json!("upscale");
    p["modelKey"] = json!(model);
    p["apiCostMicros"] = json!(amount("apiCostMicros")?);
    let input = json!({"mode":kind,"upscale":{"sha256":sha,"resourceId":r.id,"sourceNodeId":from,"processorNodeId":processor,
        "scale":sets["scale"],"format":fmt},"config":{"credentialRef":"beeftv","model":id,"channelId":"beeftv"}});
    let task = repo::CreateTaskInput {
        project_id: c.id.clone(),
        task_type: "team_upscale".into(),
        model,
        provider: "beeftv".into(),
        client_operation_id: None,
        operation: "upscale".into(),
        prompt: String::new(),
        input_json: input.to_string(),
    };
    Ok((
        Order {
            node: out.into(),
            copy_of: None,
            pricing: p,
            setting: Kind::Upscale.key().into(),
            config_revision: 0,
            task,
            bind: true,
            held: false,
        },
        q,
    ))
}
async fn process(
    s: AppState,
    h: HeaderMap,
    body: Value,
    confirm: bool,
    batch: bool,
) -> ApiResult<Value> {
    let m = actor(&s, &h, true).await?;
    let mut fields = vec!["canvasId"];
    if confirm {
        fields.extend(["operationId", "canvasRevision"])
    }
    let mut row_fields = vec!["processorNodeId", "sourceNodeId", "outputNodeId"];
    if confirm {
        row_fields.extend(["quoteHash", "rateRevision"])
    }
    if batch {
        fields.push("items")
    } else {
        fields.extend(&row_fields)
    }
    strict(&body, &fields)?;
    let op = if confirm {
        key(&body, "operationId")?
    } else {
        ""
    };
    let digest = hash(&body);
    if confirm && let Some(v) = replay(&s, &m, op, &digest, "upscale", batch).await? {
        return Ok(ok(v));
    }
    let c = canvas(&s, &m, &body, confirm).await?;
    let doc = serde_json::from_str(&c.payload_json).map_err(|_| stale())?;
    let rates = Kind::Upscale.load(&s.db).await?;
    let requests = if batch {
        body["items"]
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(invalid)?
    } else {
        std::slice::from_ref(&body)
    };
    if requests.is_empty() || requests.len() > 24 {
        return Err(invalid().into());
    }
    let mut orders = vec![];
    let mut quotes = vec![];
    let mut total = 0_i64;
    let mut seen = std::collections::HashSet::new();
    for item in requests {
        if batch {
            strict(item, &row_fields)?
        }
        if !seen.insert(key(item, "outputNodeId")?) {
            return Err(invalid().into());
        }
        let (order, q) = prepare(&s, &c, &doc, &m.id, item, &rates).await?;
        if confirm
            && (q["quoteHash"] != item["quoteHash"]
                || q["pricing"]["rateRevision"] != item["rateRevision"])
        {
            return Err(stale().into());
        }
        if !batch && !confirm {
            return Ok(ok(q));
        }
        total += q["pricing"]["points"].as_i64().ok_or_else(invalid)?;
        orders.push(order);
        quotes.push(q)
    }
    if !confirm {
        return Ok(ok(
            json!({"canvasId":c.id,"canvasRevision":c.revision,"items":quotes,"totalPoints":total}),
        ));
    }
    let dir = SystemModels::directory(&s);
    let snapshot = connection::Snapshot::load(&dir)?;
    let cred = snapshot.credential(&dir)?;
    let (conn, target) = cred.fingerprints();
    for order in &mut orders {
        let mut input: Value =
            serde_json::from_str(&order.task.input_json).map_err(AppError::internal)?;
        input["config"]["managedReceipt"] = json!({"connection":conn,"target":target,"protocol":"managed-media-v1","model":input["config"]["model"]});
        order.task.input_json = input.to_string();
        order.config_revision = snapshot.revision as i64;
    }
    Ok(ok(commit(
        &s,
        Submission {
            canvas: c,
            member: m.id,
            operation: op.into(),
            digest,
            scene: "upscale".into(),
            hosted: s.security.require_auth,
            batch,
            items: orders,
        },
    )
    .await?))
}
async fn by_op(s: AppState, h: HeaderMap, id: String, batch: bool) -> ApiResult<Value> {
    let m = actor(&s, &h, false).await?;
    let rows = jobs::operation(s.db.pool(), &m.team_id, &id)
        .await
        .map_err(db_error)?;
    if rows
        .iter()
        .any(|r| r.scene != "upscale" || r.member_id != m.id || r.batch != batch)
    {
        return Err(missing().into());
    }
    Ok(ok(receipt(&rows, true)?))
}
async fn state(s: AppState, h: HeaderMap, id: String, action: &str) -> ApiResult<Value> {
    let m = actor(&s, &h, action != "status").await?;
    let row = jobs::find(s.db.pool(), &m.team_id, &id, false)
        .await
        .map_err(db_error)?;
    if row.scene != "upscale" {
        return Err(missing().into());
    }
    let mut data = act(&s, &m, row, action).await?;
    data.as_object_mut().unwrap().retain(|k, _| {
        matches!(
            k.as_str(),
            "charge" | "taskStatus" | "progress" | "outcome" | "error" | "errorCode"
        )
    });
    Ok(ok(data))
}
pub(super) fn routes() -> Router<AppState> {
    let mut router=Router::new().route("/team/upscale/capabilities",get(|State(s):State<AppState>,h:HeaderMap|async move{
        actor(&s,&h,false).await?;
        Ok::<_,ApiError>(ok(json!({"modes":pricing::upscale_modes(),"supportedSourceTypes":TYPES,"videoAvailable":ffmpeg::resolve_ffprobe().is_ok()})))
    }));
    for (path, confirm, batch) in [
        ("quote", false, false),
        ("submit", true, false),
        ("batch/quote", false, true),
        ("batch/submit", true, true),
    ] {
        router = router.route(
            &format!("/team/upscale/{path}"),
            post(move |State(s), h, Json(b)| process(s, h, b, confirm, batch)),
        );
    }
    router
        .route(
            "/team/upscale/by-operation/{id}",
            get(|State(s), h, Path(id)| by_op(s, h, id, false)),
        )
        .route(
            "/team/upscale/batch/by-operation/{id}",
            get(|State(s), h, Path(id)| by_op(s, h, id, true)),
        )
        .route(
            "/team/upscale/task/{id}",
            get(|State(s), h, Path(id)| state(s, h, id, "status")),
        )
        .route(
            "/team/upscale/task/{id}/cancel",
            post(|State(s), h, Path(id)| state(s, h, id, "cancel")),
        )
        .route(
            "/team/upscale/task/{id}/recover",
            post(|State(s), h, Path(id)| state(s, h, id, "recover")),
        )
}
