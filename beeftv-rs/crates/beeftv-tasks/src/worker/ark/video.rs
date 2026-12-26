use super::*;
use crate::worker::ResolvedTaskProvider;
use beeftv_db::models::TaskRow;

const ARRAYS: [(&str, &str); 3] = [
    ("referenceImages", "Image"),
    ("referenceVideos", "Video"),
    ("referenceAudios", "Audio"),
];

fn opted_in(input: &Value) -> bool {
    let flag = &input["config"]["videoArkPrivateAssetUpload"];
    match flag {
        Value::Bool(on) => *on,
        Value::Number(v) => v.as_i64() == Some(1),
        Value::String(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "true" | "1" | "yes" | "on"
        ),
        Value::Null => true,
        _ => false,
    }
}

fn replace(item: &mut Value, id: &str) -> Result<()> {
    let media = item.as_object_mut().ok_or_else(missing)?;
    media.remove("dataUrl");
    media.remove("dataURL");
    media.remove("storageKey");
    let uri = format!("asset://{id}");
    media.insert("url".into(), json!(uri));
    media.insert("value".into(), json!(uri));
    Ok(())
}

fn explicit(item: &Value) -> Result<Option<String>> {
    let mut supplied = None;
    for field in ["url", "value", "dataUrl"] {
        if let Some(id) = item[field]
            .as_str()
            .and_then(|s| s.trim().strip_prefix("asset://"))
        {
            if !valid_id(id) || supplied.as_deref().is_some_and(|v| v != id) {
                return Err(missing());
            }
            supplied = Some(id.to_string());
        }
    }
    Ok(supplied)
}

/// 明确输入的 asset:// 不需要再上传。只有受保护的服务端可以自动导入工作区素材。
pub(in crate::worker) async fn prepare(
    host: Option<&Host>,
    db: &Database,
    task: &TaskRow,
    provider: &ResolvedTaskProvider,
    input: &mut Value,
) -> Result<bool> {
    let protocol = provider.plugin_id.as_deref().unwrap_or_default();
    let was_pending = task.attempts > 1
        && db::preparing(db.pool(), &task.user_id, &task.id)
            .await
            .map_err(db_error)?;
    if !beeftv_providers::ark_private_assets::video(protocol, &provider.base_url) {
        return if was_pending { Err(stale()) } else { Ok(false) };
    }
    let mut refs = vec![];
    let mut explicit_ids = Vec::new();
    for (key, kind) in ARRAYS {
        for (idx, item) in input[key].as_array_mut().into_iter().flatten().enumerate() {
            let resource = item["storageKey"]
                .as_str()
                .and_then(|s| s.trim().strip_prefix("resource:"))
                .map(str::trim);
            match (resource, explicit(item)?) {
                (Some(_), Some(_)) => {
                    return Err(error(
                        "ark_reference_invalid",
                        "不能同时指定本地素材和方舟素材 ID",
                    ));
                }
                (None, Some(id)) => {
                    replace(item, &id)?;
                    explicit_ids.push(id);
                }
                (Some(id), None) => refs.push((key, idx, kind, id.to_string())),
                _ => {}
            }
        }
    }
    let supplied = !explicit_ids.is_empty();
    let team_id = if task.task_type.starts_with("team_") {
        task.id.as_str()
    } else {
        ""
    };
    if let Some(host) = host {
        for id in explicit_ids {
            let known = db::scopes(host.site.primary.pool(), &sha256_hex(&id))
                .await
                .map_err(db_error)?;
            // 不认识的外部 ID 按用户显式选择交给其上游账号鉴权；本站导入的必须重新核对授权。
            if known.is_empty() {
                continue;
            }
            let s = host
                .session(&task.user_id, team_id, host.load().await?)
                .await?;
            if !known.contains(&s.scope) || !s.endpoint.accepts_model(&provider.base_url) {
                return Err(missing());
            }
            let (resource, tag) = db::active_resource(db.pool(), &task.user_id, &s.scope, &id)
                .await
                .map_err(db_error)?
                .ok_or_else(missing)?;
            if source::tag(&source::resource(&s, &resource).await?) != tag {
                return Err(stale());
            }
        }
    }
    let Some(host) = host.filter(|_| opted_in(input) && !refs.is_empty()) else {
        return if was_pending {
            Err(stale())
        } else {
            Ok(supplied)
        };
    };
    let cfg = host.load().await?;
    if !cfg.enabled {
        return if was_pending {
            Err(stale())
        } else {
            Ok(supplied)
        };
    }
    let session = host.session(&task.user_id, team_id, cfg).await?;
    if session.workspace.db.data_dir() != db.data_dir()
        || !session.endpoint.accepts_model(&provider.base_url)
    {
        return Err(error(
            "ark_endpoint_mismatch",
            "参考素材与配置的方舟区域或服务地址不匹配，未自动上传",
        ));
    }

    // 先验证整批归属和类型。任一引用无效时不产生部分上传。
    let mut media = Vec::new();
    for (key, idx, kind, id) in refs {
        let resource = source::resource(&session, &id).await?;
        if source::kind(&resource)? != kind {
            return Err(error("ark_reference_type", "参考素材与引用类型不一致"));
        }
        media.push((key, idx, resource));
    }
    let identities = media
        .iter()
        .map(|(key, idx, r)| (*key, *idx, source::tag(r)))
        .collect::<Vec<_>>();
    let tag = sha256_hex(
        &json!([
            provider.base_url,
            provider.model,
            protocol,
            provider.api_key,
            identities
        ])
        .to_string(),
    );
    db::start_review(db.pool(), &task.user_id, &task.id, &session.scope, &tag)
        .await
        .map_err(db_error)?;
    for (key, idx, r) in media {
        let upstream = host.ensure(&session, &r).await?;
        replace(&mut input[key][idx], &upstream)?;
    }
    host.current(&session).await?;
    Ok(true)
}
