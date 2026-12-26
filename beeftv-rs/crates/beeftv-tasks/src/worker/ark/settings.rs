use super::*;
use beeftv_core::crypto;
use beeftv_providers::ark_private_assets::normalize_region;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Update {
    enabled: bool,
    region: String,
    project_name: String,
    access_key_id: String,
    access_key_secret: String,
}
fn corrupt() -> AppError {
    error(
        "ark_settings_invalid",
        "方舟素材库设置损坏或密钥不可用，原设置未被覆盖",
    )
}
pub(super) fn endpoint(s: &Settings) -> Result<Endpoint> {
    if !s.enabled || s.access_key_id.is_empty() || s.access_key_secret.is_empty() {
        return Err(error(
            "ark_settings_required",
            "请由管理员启用方舟素材库并填写 IAM Access Key 和 Secret Key",
        ));
    }
    if s.access_key_id.len() > 256
        || !s
            .access_key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || s.access_key_secret.len() > 4096
        || s.access_key_secret.chars().any(char::is_control)
    {
        return Err(error("ark_settings_invalid", "方舟素材库访问凭据格式无效"));
    }
    if s.project_name.is_empty()
        || s.project_name.len() > 160
        || s.project_name.chars().any(char::is_control)
    {
        return Err(error("ark_settings_invalid", "请填写有效的方舟项目名"));
    }
    Endpoint::configured(&s.region)
        .ok_or_else(|| error("ark_settings_invalid", "方舟素材库区域或服务地址配置无效"))
}
fn encode(db: &Database, s: &Settings) -> Result<String> {
    let mut stored = s.clone();
    stored.access_key_secret =
        crypto::encrypt(db.data_dir(), &s.access_key_secret).map_err(|_| corrupt())?;
    serde_json::to_string(&stored).map_err(|_| corrupt())
}

impl Host {
    async fn read_locked(&self) -> Result<(Settings, Option<db::Settings>)> {
        let db = &self.site.primary;
        let Some(row) = db::settings(db.pool()).await.map_err(db_error)? else {
            return Ok((Settings::default(), None));
        };
        let mut s: Settings = serde_json::from_str(&row.value_json).map_err(|_| corrupt())?;
        s.region = normalize_region(&s.region).unwrap_or_else(|| s.region.trim().to_owned());
        s.project_name = s.project_name.trim().into();
        s.access_key_id = s.access_key_id.trim().into();
        s.default_group_id = s.default_group_id.trim().into();
        if s.access_key_secret.starts_with(crypto::PREFIX) {
            s.access_key_secret =
                crypto::decrypt(db.data_dir(), &s.access_key_secret).map_err(|_| corrupt())?;
        } else if !s.access_key_secret.is_empty() {
            let next = encode(db, &s)?;
            db::save_settings(db.pool(), Some(&row.value_json), &next, &row.updated_by)
                .await
                .map_err(db_error)?;
            return Ok((s, db::settings(db.pool()).await.map_err(db_error)?));
        }
        Ok((s, Some(row)))
    }
    pub(super) async fn load(&self) -> Result<Settings> {
        let _guard = self.lock("settings").await;
        Ok(self.read_locked().await?.0)
    }
    pub async fn public_settings(&self) -> Result<Value> {
        let _guard = self.lock("settings").await;
        let (s, row) = self.read_locked().await?;
        Ok(
            json!({"enabled":s.enabled,"region":s.region,"projectName":s.project_name,
            "accessKeyId":s.access_key_id,"hasAccessKeySecret":!s.access_key_secret.is_empty(),
            "createdAt":row.as_ref().map(|v|&v.created_at),"updatedAt":row.as_ref().map(|v|&v.updated_at),
            "updatedBy":row.as_ref().map(|v|&v.updated_by)}),
        )
    }
    pub async fn update_settings(&self, actor: &str, req: Update) -> Result<Value> {
        if actor.trim().is_empty() || self.workspace()?.account.is_some() {
            return Err(missing());
        }
        let guard = self.lock("settings").await;
        let (current, row) = self.read_locked().await?;
        let mut next = Settings {
            enabled: req.enabled,
            region: normalize_region(&req.region).unwrap_or_else(|| req.region.trim().into()),
            project_name: req.project_name.trim().into(),
            access_key_id: req.access_key_id.trim().into(),
            access_key_secret: req.access_key_secret.trim().into(),
            default_group_id: String::new(),
        };
        if next.access_key_id == current.access_key_id {
            if next.access_key_secret.is_empty() {
                next.access_key_secret = current.access_key_secret;
            }
            if next.region == current.region && next.project_name == current.project_name {
                next.default_group_id = current.default_group_id;
            }
        }
        if next.enabled {
            endpoint(&next)?;
        }
        let db = &self.site.primary;
        let value = encode(db, &next)?;
        db::save_settings(
            db.pool(),
            row.as_ref().map(|r| r.value_json.as_str()),
            &value,
            actor,
        )
        .await
        .map_err(db_error)?;
        drop(guard);
        self.public_settings().await
    }
}
