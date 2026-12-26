//! 两次确认之间只读取和校验云端草稿，不将“上传成功”当成“允许提交”。
use super::*;
use axum::{extract::Path, http::HeaderMap};
use serde::Deserialize;
use transport::Market;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Upload {
    confirmed: bool,
    archive_sha256: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Submit {
    confirmed: bool,
    revision: u64,
    preview_digest: String,
}

fn terminal(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("submitted" | "in_review" | "published" | "rejected" | "withdrawn")
    )
}
fn revision(data: &Value) -> Result<u64> {
    data["revision"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(integrity)
}
fn submission(data: &Value) -> Result<String> {
    Ok(data["submissionId"]
        .as_str()
        .filter(|v| valid_id(v))
        .ok_or_else(integrity)?
        .into())
}
fn preview_digest(data: &Value) -> Result<&str> {
    data["previewDigest"]
        .as_str()
        .filter(|digest| {
            !digest.is_empty()
                && digest.len() <= 256
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        })
        .ok_or_else(integrity)
}
fn ensure_draft(draft: &Value, id: &str) -> Result<()> {
    if submission(draft)? != id || draft["status"].as_str().is_none_or(|s| s.is_empty()) {
        return Err(integrity());
    }
    revision(draft)?;
    Ok(())
}

struct Session<'a> {
    s: &'a AppState,
    hub: Market,
    auth: String,
    plan: db::Plan,
}
impl<'a> Session<'a> {
    async fn new(s: &'a AppState, plan: db::Plan) -> Result<Self> {
        let hub = Market::configured()?;
        if !plan.endpoint.is_empty() && plan.endpoint != hub.fingerprint() {
            return Err(AppError::forbidden("该稿件属于其他技能市场站点").into());
        }
        let auth = authorization::token(s, &hub).await?;
        Ok(Self { s, hub, auth, plan })
    }
    async fn save(&mut self) -> Result<()> {
        db::update(
            &self.s.db,
            &self.s.workspace_id,
            &mut self.plan,
            &self.hub.fingerprint(),
        )
        .await?;
        Ok(())
    }
    async fn invalidate(&mut self) -> Result<()> {
        self.plan.data["preview"] = Value::Null;
        self.plan.data["instruction"] = json!("");
        self.plan.data["status"] = json!("needs_preview");
        self.save().await
    }
    async fn cloud(&self, id: &str) -> Result<Value> {
        let draft = self
            .hub
            .get(&format!("submissions/{id}"), &self.auth)
            .await?;
        ensure_draft(&draft, id)?;
        Ok(draft)
    }
    async fn finish(&mut self, draft: &Value) -> Result<()> {
        if !terminal(&draft["status"]) {
            return Err(integrity());
        }
        self.plan.data["status"] = draft["status"].clone();
        self.plan.data["revision"] = draft["revision"].clone();
        self.plan.data["reviewReason"] = draft["reviewReason"].clone();
        self.save().await
    }
    async fn refresh(&mut self) -> Result<()> {
        let id = submission(&self.plan.data)?;
        // 获取新预览失败也不能留下旧的发布许可。
        self.invalidate().await?;
        let draft = self.cloud(&id).await?;
        if terminal(&draft["status"]) {
            return self.finish(&draft).await;
        }
        if !matches!(
            draft["status"].as_str(),
            Some("draft" | "ready_to_submit" | "validated")
        ) {
            return Err(integrity());
        }
        let current = self
            .hub
            .post(
                &format!("submissions/{id}/validate"),
                &self.auth,
                "",
                json!({"revision":revision(&draft)?}),
            )
            .await?;
        ensure_draft(&current, &id)?;
        if terminal(&current["status"]) {
            return self.finish(&current).await;
        }
        let mut preview = self
            .hub
            .get(&format!("submissions/{id}/preview"), &self.auth)
            .await?;
        let rev = revision(&current)?;
        if submission(&preview)? != id
            || revision(&preview)? != rev
            || !current["archiveBytes"].is_u64()
            || !package::same(&preview["files"], &current["files"])
        {
            return Err(conflict("云端稿件与预览内容不一致，请重新读取"));
        }
        preview_digest(&preview)?;
        if preview["warnings"].is_null() {
            preview["warnings"] = json!([])
        }
        if !preview["warnings"].is_array() || !preview["metadata"].is_object() {
            return Err(integrity());
        }
        if self.plan.data["publicationTarget"] == "existing"
            && preview["metadata"]["skillId"] != self.plan.data["marketSkillId"]
        {
            return Err(bad_destination());
        }
        let bytes = self
            .hub
            .archive(&format!("submissions/{id}/archive"), &self.auth)
            .await?;
        let mut files = package::verify(bytes, &current, &preview["files"], true).await?;
        let instruction = String::from_utf8(files.remove("SKILL.md").ok_or_else(integrity)?)
            .map_err(|_| integrity())?;
        self.plan.data["instruction"] = json!(instruction);
        self.plan.data["revision"] = json!(rev);
        self.plan.data["metadata"] = preview["metadata"].clone();
        self.plan.data["files"] = preview["files"].clone();
        self.plan.data["reviewReason"] = draft["reviewReason"].clone();
        self.plan.data["preview"] = preview;
        self.plan.data["status"] = json!("awaiting_submit_confirmation");
        self.save().await
    }

    async fn upload(&mut self) -> Result<()> {
        let existing = self.plan.data["submissionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .is_some();
        let mut bytes = None;
        if !existing {
            bytes = Some(plans::snapshot(self.s, &self.plan.data).await?);
            let key = format!(
                "{}-create",
                self.plan.data["planId"].as_str().ok_or_else(invalid)?
            );
            // 先持久绑定站点。即使首个响应丢失，也只能用原操作号重试同一市场。
            self.save().await?;
            let draft = self
                .hub
                .post(
                    "submissions",
                    &self.auth,
                    &key,
                    self.plan.data["metadata"].clone(),
                )
                .await?;
            let new_id = submission(&draft)?;
            ensure_draft(&draft, &new_id)?;
            self.plan.data["submissionId"] = json!(new_id);
            self.plan.data["revision"] = json!(revision(&draft)?);
            self.plan.data["status"] = json!("uploading");
            self.save().await?;
        }
        let id = submission(&self.plan.data)?;
        let draft = self.cloud(&id).await?;
        if terminal(&draft["status"]) {
            return self.finish(&draft).await;
        }
        if !matches!(draft["status"].as_str(), Some("draft" | "ready_to_submit")) {
            return Err(integrity());
        }
        if draft["contentHash"].as_str().is_some_and(|s| !s.is_empty()) {
            if draft["contentHash"] != self.plan.data["contentHash"]
                || !package::same(&draft["files"], &self.plan.data["files"])
            {
                self.invalidate().await?;
                return Err(conflict("云端文件已变化，请读取最新预览"));
            }
            return self.refresh().await;
        }
        if self.plan.data["status"] != "uploading"
            || draft["files"].as_array().is_some_and(|a| !a.is_empty())
        {
            return Err(conflict("云端稿件已更改，请刷新后确认"));
        }
        let rev = revision(&draft)?;
        let archive = if let Some(bytes) = bytes {
            bytes
        } else {
            plans::snapshot(self.s, &self.plan.data).await?
        };
        self.plan.data["revision"] = json!(rev);
        self.save().await?;
        let returned = self
            .hub
            .upload(
                &format!("submissions/{id}/uploads"),
                &self.auth,
                rev,
                archive,
            )
            .await?;
        ensure_draft(&returned, &id)?;
        if returned["contentHash"] != self.plan.data["contentHash"]
            || !package::same(&returned["files"], &self.plan.data["files"])
        {
            self.invalidate().await?;
            return Err(conflict("上传回执中的文件与本机确认内容不一致"));
        }
        self.refresh().await
    }
    async fn submit(&mut self, confirmation: &Submit) -> Result<()> {
        let id = submission(&self.plan.data)?;
        let draft = self.cloud(&id).await?;
        if terminal(&draft["status"]) {
            return self.finish(&draft).await;
        }
        let mut latest = self
            .hub
            .get(&format!("submissions/{id}/preview"), &self.auth)
            .await?;
        if latest["warnings"].is_null() {
            latest["warnings"] = json!([])
        }
        if draft["revision"] != confirmation.revision
            || latest != self.plan.data["preview"]
            || !package::same(&draft["files"], &latest["files"])
        {
            self.invalidate().await?;
            return Err(conflict("服务器预览已变化，请重新读取并确认"));
        }
        let key = format!(
            "{}-submit-{}",
            self.plan.data["planId"].as_str().ok_or_else(invalid)?,
            confirmation.preview_digest
        );
        let result=self.hub.post(&format!("submissions/{id}/submit"),&self.auth,&key,
            json!({"revision":confirmation.revision,"previewDigest":confirmation.preview_digest})).await?;
        ensure_draft(&result, &id)?;
        self.finish(&result).await
    }
}

fn bad_destination() -> Failure {
    err(
        409,
        "invalid_publication_target",
        "云端投稿目标已变化，请检查目标编号",
    )
}
pub(super) async fn upload(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    req: Request,
) -> Reply {
    crate::assistant_access::require_ui(&s, &headers)?;
    let input: Upload = payload(req, 4096).await?;
    if !input.confirmed {
        return Err(AppError::bad_request("请先确认本次上传的文件").into());
    }
    let _guard = writing(&s).await?;
    let plan = plans::load(&s, &id).await?;
    if !package::hash(&plan.data["archiveSha256"])
        || plan.data["archiveSha256"] != input.archive_sha256
    {
        return Err(conflict("待上传文件已变化，请重新确认"));
    }
    if terminal(&plan.data["status"]) {
        return Ok(ok(plan.data));
    }
    plans::validate_for_upload(&plan.data)?;
    let mut session = Session::new(&s, plan).await?;
    session.upload().await?;
    Ok(ok(session.plan.data))
}
pub(super) async fn refresh(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    crate::assistant_access::require_ui(&s, &headers)?;
    let _guard = writing(&s).await?;
    let plan = plans::load(&s, &id).await?;
    if plan.data["submissionId"]
        .as_str()
        .is_none_or(|v| v.is_empty())
    {
        return Err(AppError::bad_request("请先确认上传文件").into());
    }
    let mut session = Session::new(&s, plan).await?;
    session.refresh().await?;
    Ok(ok(session.plan.data))
}

pub(super) async fn submit(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    req: Request,
) -> Reply {
    crate::assistant_access::require_ui(&s, &headers)?;
    let input: Submit = payload(req, 4096).await?;
    if !input.confirmed {
        return Err(AppError::bad_request("请先确认本次公开内容").into());
    }
    let _guard = writing(&s).await?;
    let plan = plans::load(&s, &id).await?;
    let preview = &plan.data["preview"];
    if preview["revision"] != input.revision
        || preview["previewDigest"] != input.preview_digest
        || preview_digest(preview).is_err()
        || input.revision == 0
    {
        return Err(conflict("预览已变化，请刷新后重新确认"));
    }
    if terminal(&plan.data["status"]) {
        return Ok(ok(plan.data));
    }
    if plan.data["status"] != "awaiting_submit_confirmation" {
        return Err(conflict("请重新打开当前预览"));
    }
    let mut session = Session::new(&s, plan).await?;
    session.submit(&input).await?;
    Ok(ok(session.plan.data))
}

pub(crate) async fn status(
    s: &AppState,
    canvas: &str,
    id: &str,
) -> std::result::Result<Value, AppError> {
    let run = async {
        let _guard = writing(s).await?;
        let mut plan = plans::load(s, id).await?;
        if canvas.is_empty() || plan.data["canvasId"] != canvas {
            return Err(AppError::not_found("投稿记录不存在").into());
        }
        if plan.data["submissionId"]
            .as_str()
            .is_some_and(|v| !v.is_empty())
        {
            let remote = submission(&plan.data)?;
            let mut session = Session::new(s, plan).await?;
            let draft = session.cloud(&remote).await?;
            if terminal(&draft["status"]) {
                session.finish(&draft).await?;
            } else if !session.plan.data["preview"].is_null()
                && session.plan.data["preview"]["revision"] != draft["revision"]
            {
                session.invalidate().await?;
            }
            plan = session.plan;
        }
        Ok::<_, Failure>(json!({"plan":plan.data}))
    }
    .await;
    run.map_err(|f| *f.error)
}
