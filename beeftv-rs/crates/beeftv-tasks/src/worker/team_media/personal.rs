//! 个人官方媒体。提交协议在受理后由官方目录决定；有原单号的任务绝不重新探测、上传或提交。
use super::*;
use beeftv_db::repo::CancellationObservation;
use beeftv_db::repo_managed_media::{self as journal, Transport};
mod legacy;
mod options;
mod receipt;
mod references;

pub(in crate::worker) fn selected(t: &TaskRow, input: &Value) -> bool {
    !t.task_type.starts_with("team_")
        && !is_personal_upscale(t)
        && input["config"]["credentialRef"] == "beeftv"
        && input["config"]["managedReceipt"]["wire"] == PROTOCOL
}

fn valid_id(id: &str) -> bool {
    (1..=192).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

fn unknown() -> TaskRunError {
    TaskRunError::failed("SUBMISSION_UNKNOWN", "原任务受理状态未确认，未重新提交")
}

fn definite(e: &TaskRunError) -> bool {
    matches!(e,TaskRunError::Failed{code,..} if code=="UPSTREAM_FAILED")
}

struct Request {
    wire: Transport,
    payload: Value,
}

async fn prepare(
    c: &Client<'_>,
    db: &Database,
    store: &LocalResourceStore,
    t: &TaskRow,
    kind: &str,
    input: &Value,
) -> Run<Request> {
    let receipt = &input["config"]["managedReceipt"];
    if c.provider.provider_label != "beeftv"
        || !valid_id(&t.id)
        || receipt["media"] != kind
        || t.task_type.strip_prefix("canvas_").unwrap_or(&t.task_type) != kind
    {
        return Err(before());
    }
    let discovery = c.discover().await.map_err(|_| before())?;
    let supported = discovery["media_protocol"]["supported_media_types"]
        .as_array()
        .is_some_and(|items| items.iter().any(|v| v == kind));
    let wire = match kind {
        "image" if !supported => return Err(before()),
        "audio" if !supported => Transport::Speech,
        "video" if !supported => Transport::Video,
        "image" | "video" | "audio" => Transport::Envelope,
        _ => return Err(before()),
    };
    let mut rows = discovery["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["id"] == c.provider.model);
    let model = rows.next().unwrap_or(&Value::Null);
    if rows.next().is_some() {
        return Err(before());
    }
    let refs = references::ordered(input, kind)?;
    let mut payload = options::build(c, t, kind, input, model, &refs, wire)?;
    let image_limit = if kind == "image" {
        model
            .get("image_capabilities")
            .unwrap_or(&receipt["imageCapabilities"])["references"]["maxImageBytes"]
            .as_u64()
            .filter(|&n| n > 0)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    let uploaded = references::upload(c, db, store, t, &refs, image_limit).await?;
    if !uploaded.is_empty() {
        payload["input"]["references"] = Value::Array(uploaded);
    }
    // 参考上传可能很慢。发送计费请求前再次核对连接，不允许转到新账号。
    let current =
        crate::worker::managed::resolve(db.data_dir(), &t.model, input)?.ok_or_else(before)?;
    if current.base_url != c.provider.base_url
        || current.model != c.provider.model
        || current.api_key != c.provider.api_key
    {
        return Err(before());
    }
    if wire == Transport::Video {
        payload = legacy::video_payload(&payload)?;
    }
    Ok(Request { wire, payload })
}

async fn poll(c: &Client<'_>, db: &Database, t: &TaskRow, kind: &str) -> Run<Value> {
    if !valid_id(&t.id) {
        return Err(pending());
    }
    let mut v = c
        .request(&format!("/media/tasks/{}?media_type={kind}", t.id), None)
        .await?;
    receipt::record(db, t, &t.id, &mut v, kind, &c.provider.model).await?;
    Ok(v)
}

pub(in crate::worker) async fn observe(
    db: &Database,
    provider: &ResolvedTaskProvider,
    t: &TaskRow,
    kind: &str,
) -> CancellationObservation {
    use CancellationObservation::*;
    let Ok(c) = Client::new(provider) else {
        return Unavailable;
    };
    let v = match journal::transport(db.pool(), t).await {
        Ok(Some(Transport::Envelope)) if t.provider_request_id == t.id => {
            poll(&c, db, t, kind).await
        }
        Ok(Some(Transport::Video)) if kind == "video" => {
            legacy::query(&c, db, t, &t.provider_request_id).await
        }
        _ => return Unavailable,
    };
    let Ok(v) = v else { return Unavailable };
    match receipt::classify(&v) {
        receipt::Status::Ready => Completed,
        receipt::Status::Failed
            if matches!(field(&v, "status"), "cancelled" | "canceled")
                || field(&v, "billing_state") == "refunded" =>
        {
            Confirmed
        }
        receipt::Status::Failed => Failed,
        receipt::Status::Waiting => Running,
        receipt::Status::Unclear => Unavailable,
    }
}

pub(in crate::worker) async fn run(
    db: &Database,
    store: &LocalResourceStore,
    t: &TaskRow,
    provider: &ResolvedTaskProvider,
    kind: &str,
    input: &Value,
    cancel: &mut watch::Receiver<bool>,
) -> Run<TaskOutcome> {
    let c = Client::new(provider)?;
    let mut first = None;
    if t.provider_request_id.is_empty() {
        let request = tokio::select! {
            biased;
            _=cancel.changed()=>return Err(TaskRunError::Cancelled),
            v=prepare(&c,db,store,t,kind,input)=>v?,
        };
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        if !journal::begin(db.pool(), t, request.wire)
            .await
            .map_err(|_| unknown())?
        {
            return Err(unknown());
        }
        match request.wire {
            Transport::Video => {
                return legacy::video(&c, db, t, Some(&request.payload), cancel).await;
            }
            Transport::Speech => return legacy::speech(&c, t, &request.payload).await,
            Transport::Envelope => {}
        }
        // 即使 POST 响应丢失也只能查询这个 task_ref。绝不改走备用渠道或重新买单。
        match c.request("/media/tasks", Some(&request.payload)).await {
            Ok(mut v) if receipt::matches(&v, &t.id, kind, &provider.model) => {
                receipt::record(db, t, &t.id, &mut v, kind, &provider.model).await?;
                first = Some(v);
            }
            Err(err) if definite(&err) => return Err(err),
            _ => {}
        }
    } else {
        match journal::transport(db.pool(), t)
            .await
            .map_err(|_| pending())?
        {
            Some(Transport::Envelope) if t.provider_request_id == t.id => {}
            Some(Transport::Video) if kind == "video" => {
                return legacy::video(&c, db, t, None, cancel).await;
            }
            _ => return Err(pending()),
        }
    }
    for _ in 0..300 {
        if *cancel.borrow() {
            return Err(TaskRunError::Cancelled);
        }
        let v = match first.take() {
            Some(v) => v,
            None => tokio::select! {
                _=cancel.changed()=>return Err(TaskRunError::Cancelled),
                result=poll(&c,db,t,kind)=>result?,
            },
        };
        match receipt::classify(&v) {
            receipt::Status::Ready => return receipt::deliver(&c, &t.id, kind, &v),
            receipt::Status::Failed => return Err(receipt::failed(&v)),
            receipt::Status::Unclear => return Err(pending()),
            receipt::Status::Waiting => {}
        }
        let progress = v["progress"].as_i64().unwrap_or(15).clamp(1, 90);
        if !repo::update_task_progress(db.pool(), &t.id, "polling", progress, None)
            .await
            .map_err(|_| pending())?
        {
            return Err(TaskRunError::Cancelled);
        }
        tokio::select! {_=cancel.changed()=>return Err(TaskRunError::Cancelled),_=tokio::time::sleep(Duration::from_millis(2500))=>{}}
    }
    Err(pending())
}
