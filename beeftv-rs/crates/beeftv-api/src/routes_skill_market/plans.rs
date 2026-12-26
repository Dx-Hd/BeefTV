//! 本地投稿只准备不可变文件快照。云端目标由用户单独选择，不能从本机编号或旧发布记录推断。
use super::*;
use axum::{extract::Path, http::HeaderMap};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    #[serde(default)]
    skill_id: String,
    #[serde(default)]
    source_plan_id: String,
    #[serde(default)]
    publication_target: String,
    #[serde(default)]
    market_skill_id: String,
    metadata: Value,
}

fn bad_target() -> Failure {
    err(
        400,
        "invalid_publication_target",
        "请明确选择新投稿或已有的市场技能，本机编号不能作为市场编号",
    )
}
fn target(skill: &str, kind: &str, market: &str) -> Result<()> {
    match kind {
        "new" if market.is_empty() => Ok(()),
        "existing"
            if !market.is_empty()
                && market.len() <= 80
                && market != skill
                && market
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
        {
            Ok(())
        }
        _ => Err(bad_target()),
    }
}
fn text(v: &Value, key: &str) -> Result<String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(invalid()),
    }
}
fn safe_url(text: &str) -> bool {
    text.is_empty()
        || url::Url::parse(text).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && !url.query_pairs().any(|(k, _)| {
                    matches!(
                        k.to_ascii_lowercase().as_str(),
                        "token"
                            | "access_token"
                            | "api_key"
                            | "key"
                            | "signature"
                            | "x-amz-signature"
                    )
                })
        })
}
fn required(data: &Value) -> Result<()> {
    if !data["requirements"]
        .as_array()
        .is_some_and(|a| a.iter().all(supported))
    {
        return Err(err(
            400,
            "invalid_skill_requirements",
            "requirements 只支持 beeftv.canvas、model.image、model.video、model.audio，纯文字技能请使用 []",
        ));
    }
    Ok(())
}
pub(super) fn validate_metadata(meta: &Value) -> Result<()> {
    let Some(map) = meta.as_object() else {
        return Err(invalid());
    };
    if map.keys().any(|k| {
        !matches!(
            k.as_str(),
            "skillId"
                | "name"
                | "description"
                | "versionLabel"
                | "license"
                | "sourceUrl"
                | "requirements"
                | "requirementNotes"
                | "minClientVersion"
                | "showcase"
                | "tags"
                | "aliases"
        )
    }) {
        return Err(invalid());
    }
    required(meta)?;
    if meta.to_string().len() > 32768 || transport::sensitive(&meta.to_string()) {
        return Err(invalid());
    }
    for (k, limit) in [
        ("name", 80),
        ("description", 1024),
        ("versionLabel", 128),
        ("license", 160),
    ] {
        let value = text(meta, k)?;
        if !(1..=limit).contains(&value.trim().chars().count()) {
            return Err(err(
                400,
                "invalid_publication_metadata",
                "请检查技能名称、简介、版本和许可证",
            ));
        }
    }
    if !safe_url(&text(meta, "sourceUrl")?) {
        return Err(invalid());
    }
    for key in ["aliases", "tags"] {
        if let Some(v) = meta.get(key)
            && !v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
        {
            return Err(invalid());
        }
    }
    if let Some(items) = meta.get("showcase") {
        for item in items.as_array().ok_or_else(invalid)? {
            let url = text(item, "url")?;
            if url.is_empty()
                || !safe_url(&url)
                || !matches!(item["type"].as_str(), Some("image" | "video"))
            {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

pub(super) fn validate_for_upload(plan: &Value) -> Result<()> {
    let meta = &plan["metadata"];
    validate_metadata(meta)?;
    if !text(plan, "submissionId")?.is_empty() {
        return Ok(());
    }
    let kind = text(plan, "publicationTarget")?;
    let remote = text(plan, "marketSkillId")?;
    if text(meta, "skillId")? != remote {
        return Err(bad_target());
    }
    if kind.is_empty() && plan["source"].is_null() && remote.is_empty() {
        return Ok(());
    }
    target(&text(plan, "skillId")?, &kind, &remote)
}

pub(super) async fn load(s: &AppState, id: &str) -> Result<db::Plan> {
    if !valid_id(id) {
        return Err(invalid());
    }
    match db::plan(&s.db, &s.workspace_id, id).await {
        Err(DbError::NotFound(_)) => {
            legacy::plans(s).await?;
            Ok(db::plan(&s.db, &s.workspace_id, id).await?)
        }
        fetched => Ok(fetched?),
    }
}
pub(super) async fn detail(State(s): State<AppState>, Path(id): Path<String>) -> Reply {
    Ok(ok(load(&s, &id).await?.data))
}

pub(super) async fn prepare(State(s): State<AppState>, headers: HeaderMap, req: Request) -> Reply {
    crate::assistant_access::require_ui(&s, &headers)?;
    let mut input: Prepare = payload(req, 64 << 10).await?;
    let _guard = writing(&s).await?;
    if !input.metadata.is_object() || !text(&input.metadata, "skillId")?.is_empty() {
        return Err(bad_target());
    }
    let prior = if input.source_plan_id.is_empty() {
        None
    } else {
        let old = load(&s, &input.source_plan_id).await?.data;
        if old["status"] != "awaiting_upload_confirmation"
            || !text(&old, "submissionId")?.is_empty()
        {
            return Err(conflict("该稿件已有上传记录，请先刷新状态"));
        }
        if !input.skill_id.is_empty() && old["skillId"] != input.skill_id {
            return Err(bad_target());
        }
        input.skill_id = text(&old, "skillId")?;
        Some(old)
    };
    let id = &input.skill_id;
    let (bundle, release) =
        skills::read(&s.db, &s.workspace_id, id, skills::Read::Manifest).await?;
    if bundle.owner != s.workspace_id {
        return Err(AppError::forbidden("请先将该技能复制为自己的草稿").into());
    }
    if let Some(old) = &prior
        && (old["versionId"] != bundle.pin.version_id
            || old["contentHash"] != bundle.pin.content_hash)
    {
        return Err(conflict("本机技能已更新，请检查当前文件后重新准备"));
    }
    let target_kind = if input.publication_target.is_empty() && release.is_none() {
        "new"
    } else {
        &input.publication_target
    };
    target(id, target_kind, &input.market_skill_id)?;
    let mut metadata = input.metadata;
    if let Some(map) = metadata.as_object_mut() {
        map.remove("skillId");
    }
    if target_kind == "existing" {
        metadata["skillId"] = json!(input.market_skill_id)
    }
    for (key, value) in [
        ("name", &bundle.pin.skill_name),
        ("description", &bundle.description),
        ("versionLabel", &bundle.pin.version),
    ] {
        if text(&metadata, key)?.is_empty() {
            metadata[key] = json!(value)
        }
    }
    if let Some(src) = &release {
        for field in [
            "license",
            "sourceUrl",
            "requirementNotes",
            "minClientVersion",
        ] {
            if text(&metadata, field)?.is_empty() && !src[field].is_null() {
                metadata[field] = src[field].clone()
            }
        }
        if text(&metadata, "sourceUrl")?.is_empty() {
            metadata["sourceUrl"] = json!(format!(
                "https://beeftv.app/skills/{}?release={}",
                text(src, "skillId")?,
                text(src, "releaseId")?
            ));
        }
        if metadata["requirements"].is_null() {
            metadata["requirements"] = src["requirements"].clone()
        }
    }
    for key in ["requirements", "showcase"] {
        if metadata[key].is_null() {
            metadata[key] = json!([])
        }
    }
    validate_metadata(&metadata)?;
    let archive = package::raw(&s, &bundle.pin).await?;
    let mut plan = json!({"planId":uuid::Uuid::new_v4().to_string(),"skillId":bundle.pin.skill_id,
        "versionId":bundle.pin.version_id,"contentHash":bundle.pin.content_hash,
        "instruction":bundle.entry,"files":bundle.files,"metadata":metadata,"publicationTarget":target_kind,
        "status":"awaiting_upload_confirmation","archiveSha256":digest(&archive),"createdAt":chrono::Utc::now().to_rfc3339()});
    if target_kind == "existing" {
        plan["marketSkillId"] = json!(input.market_skill_id)
    }
    if let Some(source) = release {
        plan["source"] = package::public_release(&source)
    }
    if let Some(source) = prior
        && source["canvasId"].is_string()
    {
        plan["canvasId"] = source["canvasId"].clone()
    }
    package::verify(archive.clone(), &plan, &plan["files"], true).await?;
    db::insert(&s.db, &s.workspace_id, &plan, Some(&archive)).await?;
    Ok(ok(plan))
}

// 兼容 Go 独立归档与已有助手的版本锁定草稿。每条回退路径都要核对用户确认的原始 ZIP 摘要。
pub(super) async fn snapshot(s: &AppState, plan: &Value) -> Result<Vec<u8>> {
    let key = text(plan, "archiveSha256")?;
    let bytes = if let Some(stored) = db::snapshot(&s.db, &s.workspace_id, &key).await? {
        stored
    } else if let Some(legacy) = legacy::archive(s, &text(plan, "planId")?).await? {
        legacy
    } else {
        let pin = context::Pin::parse(plan)?;
        let item = skills::get(&s.db, &s.workspace_id, &pin.skill_id).await?;
        if item["isOwner"] != true {
            return Err(AppError::forbidden("技能归属已变化").into());
        }
        package::raw(s, &pin).await?
    };
    package::verify(bytes.clone(), plan, &plan["files"], true).await?;
    Ok(bytes)
}
