use super::*;
use std::time::Duration;

fn pending() -> AppError {
    error(
        "ark_submission_unknown",
        "方舟素材上传状态待核对，未重复提交",
    )
}
fn rejection(b: &db::Binding) -> AppError {
    let detail = if b.sync_phase == "rejected" && !b.error.is_empty() {
        b.error.as_str()
    } else {
        "请更换已获得使用权的素材"
    };
    error(
        "ark_review_rejected",
        &format!("方舟可信素材审核失败：{detail}"),
    )
}
fn legacy_resume(b: &db::Binding) -> bool {
    b.sync_phase.is_empty()
        && !b.ark_asset_id.is_empty()
        && !b.asset_group_id.is_empty()
        && b.error.contains("MissingParameter.Id")
}
fn retry(b: &db::Binding) -> bool {
    b.ark_asset_id.is_empty()
        && (b.sync_phase == "retry"
            || (b.sync_phase.is_empty()
                && (b.asset_group_id.is_empty()
                    || b.error.contains("上传方舟可信素材失败")
                    || b.error.contains("方舟素材库没有返回素材 ID"))))
}
async fn save(
    s: &Session,
    b: &mut db::Binding,
    phase: &str,
    status: &str,
    message: &str,
) -> Result<()> {
    b.status = status.into();
    b.sync_phase = phase.into();
    b.error = message.into();
    db::save(s.workspace.db.pool(), b).await.map_err(db_error)
}

impl Host {
    async fn group(&self, s: &Session, legacy: &str) -> Result<String> {
        let _group = self.lock(&format!("group:{}", s.scope)).await;
        self.current(s).await?;
        if !legacy.is_empty() {
            return Ok(legacy.into());
        }
        if let Some(id) = db::group(s.workspace.db.pool(), &s.scope)
            .await
            .map_err(db_error)?
        {
            return Ok(id);
        }
        let id = s.control().create_group().await.map_err(|e| {
            error(
                "ark_group_failed",
                &format!("创建方舟素材组失败：{}", e.message),
            )
        })?;
        db::save_group(s.workspace.db.pool(), &s.scope, &id)
            .await
            .map_err(db_error)
    }

    pub(super) async fn ensure(&self, s: &Session, media: &ResourceRow) -> Result<String> {
        let _guard = self
            .lock(&format!(
                "resource:{}:{}:{}",
                self.locator, s.owner, media.id
            ))
            .await;
        self.current(s).await?;
        let tag = source::tag(media);
        if source::tag(&source::resource(s, &media.id).await?) != tag {
            return Err(stale());
        }
        let legacy_group = if s.workspace.account.is_none() && s.task_id.is_empty() {
            s.config.default_group_id.as_str()
        } else {
            ""
        };
        let mut b = db::acquire(
            s.workspace.db.pool(),
            db::Source {
                owner: &s.owner,
                resource: &media.id,
                project: &s.config.project_name,
                scope: &s.scope,
                tag: &tag,
                legacy_group,
            },
        )
        .await
        .map_err(db_error)?;
        if !b.ark_asset_id.is_empty() {
            db::remember(
                self.site.primary.pool(),
                &sha256_hex(&b.ark_asset_id),
                &s.scope,
            )
            .await
            .map_err(db_error)?;
        }
        match b.status.trim().to_ascii_lowercase().as_str() {
            "active" => {
                return if valid_id(&b.ark_asset_id) {
                    Ok(b.ark_asset_id)
                } else {
                    Err(stale())
                };
            }
            "failed" if legacy_resume(&b) => save(s, &mut b, "polling", "processing", "").await?,
            "failed" if !b.ark_asset_id.is_empty() => return Err(rejection(&b)),
            "failed" if retry(&b) => save(s, &mut b, "new", "creating", "").await?,
            "creating" if b.sync_phase == "new" || !b.ark_asset_id.is_empty() => {}
            "processing" if !b.ark_asset_id.is_empty() => {}
            _ => return Err(pending()),
        }
        if b.ark_asset_id.is_empty() {
            if b.asset_group_id.is_empty() {
                b.asset_group_id = match self.group(s, legacy_group).await {
                    Ok(group) => group,
                    Err(e) => {
                        save(s, &mut b, "retry", "failed", "创建方舟素材组失败").await?;
                        return Err(e);
                    }
                };
                save(s, &mut b, "new", "creating", "").await?;
            }
            if !valid_id(&b.asset_group_id) {
                return Err(stale());
            }
            let url = self.url(s, media).await?;
            self.current(s).await?;
            // 先持久化发送边界。进程若在 POST 后、写入素材 ID 前中断，不可凭空推断上传失败。
            save(s, &mut b, "sent", "creating", "").await?;
            let upload = s
                .control()
                .upload(&b.asset_group_id, &media.id, &url, source::kind(media)?)
                .await;
            match upload {
                Ok(id) => b.ark_asset_id = id,
                Err(e) => {
                    let phase = if e.uncertain { "uncertain" } else { "retry" };
                    save(s, &mut b, phase, "failed", "上传方舟可信素材失败").await?;
                    if e.uncertain {
                        return Err(pending());
                    }
                    return Err(error(
                        "ark_upload_failed",
                        &format!("上传方舟可信素材失败：{}", e.message),
                    ));
                }
            }
            save(s, &mut b, "polling", "processing", "").await?;
            db::remember(
                self.site.primary.pool(),
                &sha256_hex(&b.ark_asset_id),
                &s.scope,
            )
            .await
            .map_err(db_error)?;
        }
        if !valid_id(&b.ark_asset_id) {
            return Err(stale());
        }
        tokio::time::timeout(Duration::from_secs(180), self.poll(s, &mut b))
            .await
            .map_err(|_| {
                error(
                    "ark_review_pending",
                    "方舟可信素材仍在审核，稍后重试将继续查询原素材",
                )
            })?
    }

    async fn poll(&self, s: &Session, b: &mut db::Binding) -> Result<String> {
        loop {
            self.current(s).await?;
            let result = s.control().poll(&b.ark_asset_id).await.map_err(|e| {
                error(
                    "ark_poll_failed",
                    &format!(
                        "查询方舟素材审核失败：{}，稍后重试将继续查询原素材",
                        e.message
                    ),
                )
            })?;
            match result {
                Review::Active => {
                    save(s, b, "ready", "active", "").await?;
                    self.current(s).await?;
                    return Ok(b.ark_asset_id.clone());
                }
                Review::Rejected(message) => {
                    save(s, b, "rejected", "failed", &message).await?;
                    return Err(rejection(b));
                }
                Review::Pending => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
    }
}
