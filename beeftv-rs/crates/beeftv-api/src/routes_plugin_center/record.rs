use super::*;
use serde::Serialize;
use std::path::{Path, PathBuf};

pub(super) const APPLICATIONS: [&str; 6] = [
    "eagle-asset-connector",
    "prompt-optimizer",
    "portrait-clearance",
    "ai-art-critique",
    "media-conversion",
    "editor-shell",
];
pub(super) const BUNDLED: [&str; 3] = [
    "beeftv-plugin-market",
    "beeftv-plugin-ll2",
    "beeftv-plugin-ysdui",
];

pub(super) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.contains("..")
        && !s.ends_with('.')
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

pub(super) fn strval(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}

pub(super) fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}

pub(super) fn invalid() -> AppError {
    err(400, "plugin_package_invalid", "插件包格式、路径或清单无效")
}

pub(super) fn normalize(m: &mut Value) -> Result<()> {
    if !m.is_object()
        || !valid_id(strval(&m["id"]))
        || strval(&m["name"]).is_empty()
        || strval(&m["version"]).is_empty()
        || !matches!(
            strval(&m["apiVersion"]),
            "beeftv.plugin/v1" | "beeftv.plugin/v2" | "beeftv.plugin/v3"
        )
    {
        return Err(invalid());
    }
    if m["permissions"].is_null() {
        m["permissions"] = json!([]);
    }
    if !m["permissions"].is_array() || !items(&m["permissions"]).iter().all(Value::is_string) {
        return Err(invalid());
    }
    if m["contributes"].is_null() {
        m["contributes"] = json!({});
    }
    if !m["contributes"].is_object() {
        return Err(invalid());
    }
    for key in [
        "providers",
        "workflows",
        "canvasNodes",
        "skills",
        "extensions",
    ] {
        if m["contributes"][key].is_null() {
            m["contributes"][key] = json!([]);
        }
        if !m["contributes"][key].is_array() {
            return Err(invalid());
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    for p in items(&m["contributes"]["providers"]) {
        let id = strval(&p["id"]);
        if !valid_id(id)
            || !ids.insert(id)
            || items(&p["capabilities"]).is_empty()
            || items(&p["scopes"]).is_empty()
            || (!p["create"].is_object() && strval(&p["module"]).is_empty())
        {
            return Err(invalid());
        }
        for alias in items(&p["legacyAliases"]) {
            let alias = strval(alias);
            if !valid_id(alias) || !ids.insert(alias) {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Record {
    pub id: String,
    pub manifest: Value,
    pub source: String,
    pub file_name: String,
    pub package_path: String,
    pub package_sha256: String,
    pub package_dir: String,
    pub package_spec: String,
    #[serde(deserialize_with = "nullable_vec")]
    pub skill_dirs: Vec<PathBuf>,
    pub load_error: String,
    pub installed_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retired: bool,
}
fn nullable_vec<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<PathBuf>, D::Error> {
    Ok(Option::<Vec<PathBuf>>::deserialize(d)?.unwrap_or_default())
}

impl Record {
    pub fn new(mut manifest: Value, source: &str, hash: String) -> Result<Self> {
        normalize(&mut manifest)?;
        let now = chrono::Utc::now().to_rfc3339();
        Ok(Self {
            id: strval(&manifest["id"]).to_owned(),
            manifest,
            source: source.into(),
            installed_at: now.clone(),
            updated_at: now,
            package_sha256: hash,
            ..Default::default()
        })
    }
    pub fn providers(&self) -> &[Value] {
        items(&self.manifest["contributes"]["providers"])
    }
    pub fn version(&self) -> &str {
        strval(&self.manifest["version"])
    }
    pub fn name(&self) -> &str {
        strval(&self.manifest["name"])
    }
    pub fn trusted(&self) -> bool {
        matches!(self.source.as_str(), "official" | "system" | "bundled")
    }
    pub fn enabled(&self) -> bool {
        self.manifest["enabled"].as_bool().unwrap_or(true)
    }
    pub fn user_scoped(&self) -> bool {
        self.trusted()
            && (APPLICATIONS.contains(&self.id.as_str())
                || (self.providers().is_empty() && self.has_user_config()))
    }
    pub fn has_user_config(&self) -> bool {
        self.trusted()
            && (self.id == "eagle-asset-connector"
                || (!self.package_dir.is_empty()
                    && !strval(&self.manifest["client"]).is_empty()
                    && !items(&self.manifest["configuration"]["fields"]).is_empty()))
    }
    pub fn visible(&self, actor: &Actor) -> bool {
        actor.admin
            || self.user_scoped()
            || self.source == "package"
            || !self.package_dir.is_empty()
    }
    pub fn all_ids(&self) -> Vec<&str> {
        let mut ids = vec![self.id.as_str()];
        for p in self.providers() {
            ids.push(strval(&p["id"]));
            ids.extend(items(&p["legacyAliases"]).iter().map(strval));
        }
        ids
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.manifest["enabled"] = json!(enabled);
        self.updated_at = chrono::Utc::now().to_rfc3339();
        if enabled {
            self.load_error.clear();
        }
    }
    pub fn view(&self, error: &str, available: bool) -> Value {
        let mut manifest = self.manifest.clone();
        manifest["revision"] = json!(self.package_sha256);
        if !strval(&manifest["client"]).is_empty() {
            manifest["versionedFiles"] = json!(true);
        }
        manifest["trusted"] = json!(self.trusted());
        if let Some(obj) = manifest.as_object_mut() {
            obj.remove("enabled");
        }
        let mut view = json!({
            "manifest":manifest, "source":self.source,
            "fileName":file_name(&self.file_name), "package":"beeftv.plugin/package-v1",
            "sha256":self.package_sha256, "installedAt":self.installed_at, "updatedAt":self.updated_at,
            "status":if !error.is_empty(){"invalid"}else if available{"enabled"}else{"disabled"},
            "management":{
                "origin":if self.source=="bundled"{"official"}else{self.source.as_str()},
                "kind":if self.providers().is_empty() && self.source!="uploaded"{"application"}else{"protocol"},
                "activationScope":if self.user_scoped(){"user"}else{"system"},
                "configurationScope":if self.has_user_config(){"user"}else if self.user_scoped(){"none"}else{"system"},
                "builtInInterface":self.trusted() && self.package_dir.is_empty() && !self.providers().is_empty()
            }
        });
        if !error.is_empty() {
            view["error"] = json!(safe_error(error));
        }
        if self.source == "package" && !self.package_spec.is_empty() && !self.retired {
            let source = if Path::new(&self.package_spec).is_absolute() {
                "local"
            } else if super::market::npm_spec(&self.package_spec).is_some() {
                "registry"
            } else {
                "remote"
            };
            view["updateSource"] = json!(source);
        }
        if !self.package_spec.is_empty()
            && !Path::new(&self.package_spec).is_absolute()
            && !self.package_spec.contains(['\\', '?', '#'])
            && !self.package_spec.contains("://")
        {
            view["packageSpec"] = json!(self.package_spec);
        }
        if self.retired {
            view["retention"] = json!({"retired":true,"reason":"仅保留原任务和已有连接使用的协议"});
        }
        view
    }
}

pub(super) fn file_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or_default()
}

pub(super) fn safe_error(text: &str) -> String {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if [
        "://",
        "file:",
        "data:",
        "api_key",
        "api-key",
        "apikey",
        "bearer",
        "cookie",
        "secret",
        "token",
        "sk-",
        "authorization",
        "password",
        "username",
        "密钥",
        "密码",
        "用户名",
        "@",
        "localhost",
        "127.0.0.1",
        "/",
        "\\",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || text
            .split_whitespace()
            .any(|w| w.len() > 32 && w.is_ascii())
    {
        return "插件加载失败，已隐藏敏感信息".into();
    }
    text.chars().filter(|c| !c.is_control()).take(500).collect()
}

pub(super) struct UserView<'a> {
    pub platform: &'a BTreeMap<String, bool>,
    pub personal: &'a repo_plugins::Personal,
}

impl<'a> UserView<'a> {
    pub fn error(&self, r: &'a Record) -> &'a str {
        if !r.load_error.is_empty() {
            return &r.load_error;
        }
        self.personal
            .errors
            .get(&r.id)
            .filter(|(rev, _)| rev == &r.package_sha256)
            .map(|(_, message)| message.as_str())
            .unwrap_or_default()
    }
    pub fn available(&self, r: &Record) -> bool {
        r.enabled() && self.platform.get(&r.id).copied().unwrap_or(true)
    }
    pub fn view(&self, r: &'a Record) -> Value {
        r.view(self.error(r), self.available(r))
    }
    pub fn state(&self, id: &str, r: Option<&'a Record>) -> Value {
        let user_scope = r
            .map(Record::user_scoped)
            .unwrap_or_else(|| APPLICATIONS.contains(&id));
        let platform = r
            .map(|r| self.available(r))
            .unwrap_or_else(|| self.platform.get(id).copied().unwrap_or(true));
        let stored = self.personal.enabled.get(id);
        let enabled = user_scope
            && stored.copied().unwrap_or_else(|| {
                id == "media-conversion"
                    || r.is_some_and(|r| !r.package_dir.is_empty() && r.enabled())
            });
        let failed = r.is_some_and(|r| !self.error(r).is_empty());
        let mut state = json!({
            "pluginId":id, "platformAvailable":platform,
            "userEnabled":enabled, "userConfigured":user_scope && stored.is_some(),
            "effectiveEnabled":platform && !failed && (!user_scope || enabled),
            "canToggle":user_scope && platform,
            "canConfigure":platform && (id=="eagle-asset-connector" || r.is_some_and(Record::has_user_config))
        });
        if !platform {
            state["blockedReason"] = json!("管理员已停用该插件");
        } else if failed {
            state["blockedReason"] = json!("插件加载失败");
        } else if !user_scope {
            state["blockedReason"] = json!("系统插件由管理员统一管理");
        }
        state
    }
}
