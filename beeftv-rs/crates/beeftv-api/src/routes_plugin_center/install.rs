use super::*;
use archive::{Files, MAX_UPLOAD};
use axum::{
    body::to_bytes,
    extract::{FromRequest, Multipart, Request},
};
use std::{fs, path::Path as StdPath};

pub(super) struct Source {
    pub files: Files,
    pub blob: Vec<u8>,
    pub file_name: String,
    pub spec: String,
    pub name: String,
    pub version: String,
}
impl Source {
    pub fn from_npm(
        files: Files,
        blob: Vec<u8>,
        spec: String,
        name: String,
        version: String,
    ) -> Self {
        Self {
            files,
            blob,
            file_name: String::new(),
            spec,
            name,
            version,
        }
    }
    fn unpack(&self) -> Result<(Record, Vec<String>)> {
        let npm = archive::extension(&self.blob) == "tgz";
        let (manifest, skills) = self.files.descriptor(npm)?;
        if npm {
            let pkg =
                archive::json_file(self.files.entries.get("package.json").ok_or_else(invalid)?)?;
            if (!self.name.is_empty() && pkg["name"] != self.name)
                || (!self.version.is_empty()
                    && (pkg["version"] != self.version || manifest["version"] != self.version))
            {
                return Err(err(
                    409,
                    "plugin_version_mismatch",
                    "下载的插件与目标名称或版本不符",
                ));
            }
        }
        let hash = archive::hash(&self.blob);
        let mut r = Record::new(manifest, if npm { "package" } else { "uploaded" }, hash)?;
        if r.manifest.get("entry").is_some() {
            return Err(invalid());
        }
        if APPLICATIONS.contains(&r.id.as_str()) || BUNDLED.contains(&r.id.as_str()) {
            return Err(reserved());
        }
        r.file_name = if self.file_name.is_empty() {
            format!("{}.{}", r.id, archive::extension(&self.blob))
        } else {
            file_name(&self.file_name).to_string()
        };
        r.package_spec = self.spec.clone();
        snapshot::load_declarative(&r)?;
        Ok((r, skills))
    }
}

#[derive(Default)]
struct Staged {
    dir: Option<PathBuf>,
    blob: Option<PathBuf>,
}
impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = fs::remove_dir_all(dir);
        }
        if let Some(blob) = &self.blob {
            let _ = fs::remove_file(blob);
        }
    }
}
impl Staged {
    fn save(
        &mut self,
        data: &StdPath,
        r: &mut Record,
        source: &Source,
        skills: &[String],
    ) -> Result<()> {
        let (name, created) = snapshot::save_blob(data, &source.blob)?;
        if created {
            self.blob = Some(data.join("plugin-packages").join(&name));
        }
        r.package_path = name;
        if source.files.entries.len() == 1 && r.source == "uploaded" {
            return Ok(());
        }
        let plugins = snapshot::directory(data, "plugins")?;
        let parent = snapshot::directory(&plugins, &r.id)?;
        let dir = parent.join(&r.package_sha256);
        if !dir.exists() {
            let stage = parent.join(format!(".stage-{}", uuid::Uuid::new_v4()));
            self.dir = Some(stage.clone());
            source.files.write_to(&stage)?;
            fs::rename(&stage, &dir).map_err(AppError::internal)?;
            self.dir = Some(dir.clone());
        } else if Files::read_dir(&dir)?.entries != source.files.entries {
            return Err(invalid());
        }
        r.package_dir = dir.to_string_lossy().into_owned();
        r.skill_dirs = skills.iter().map(|s| dir.join(s)).collect();
        Ok(())
    }
}

fn clean_old(data: &StdPath, prior: &Record, index: &Index) {
    // 仅回收宿主自己按摘要写入的文件。迁入的旧目录归其原所有者管理。
    if prior.package_sha256.len() != 64
        || !prior.package_sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return;
    }
    if let Ok(root) = snapshot::directory(data, "plugins") {
        let parent = root.join(&prior.id);
        let dir = parent.join(&prior.package_sha256);
        if !parent.is_symlink()
            && !dir.is_symlink()
            && dir == StdPath::new(&prior.package_dir)
            && !index
                .records
                .values()
                .any(|r| r.package_dir == prior.package_dir)
        {
            let _ = fs::remove_dir_all(dir);
        }
    }
    if !prior.package_path.is_empty()
        && ["beeftv-plugin", "tgz"]
            .iter()
            .any(|ext| prior.package_path == format!("{}.{ext}", prior.package_sha256))
        && !index
            .records
            .values()
            .any(|r| r.package_path == prior.package_path)
        && let Ok(root) = snapshot::directory(data, "plugin-packages")
    {
        let _ = fs::remove_file(root.join(&prior.package_path));
    }
}

async fn install(
    s: &AppState,
    actor: &Actor,
    source: Source,
    expected: Option<Record>,
) -> ApiResult<Value> {
    let (mut record, skills) = source.unpack()?;
    let id = record.id.clone();
    ready(s).await?;
    let _guard = s.plugin_registry.lock_changes().await;
    let mut index = Index::load(&s.db).await?;
    let previous = index.records.get(&id).cloned();
    if let Some(old) = expected {
        if old.id != id
            || previous.as_ref().is_none_or(|r| {
                r.package_sha256 != old.package_sha256 || r.package_spec != old.package_spec
            })
        {
            return Err(err(
                409,
                "plugin_update_conflict",
                "插件已变更或更新包的 ID 不一致",
            )
            .into());
        }
        if market::newer(old.version(), record.version()) {
            return Err(err(409, "plugin_version_mismatch", "更新不能降级已安装的版本").into());
        }
    }
    if previous.as_ref().is_some_and(Record::trusted) {
        return Err(reserved().into());
    }
    let mut staged = Staged::default();
    staged.save(s.db.data_dir(), &mut record, &source, &skills)?;
    if let Some(package) = record.skill_package() {
        crate::routes_skills::validate_plugin(package).await?;
    }
    index.upsert(record, false)?;
    let available = index.platform.get(&id).copied().unwrap_or(true) && index.get(&id)?.enabled();
    index.set_platform(&id, available);
    index.reset = Some(id.clone());
    index
        .publish(&s.db, &s.plugin_registry, bundled(s), &actor.id)
        .await?;
    staged.dir = None;
    staged.blob = None;
    crate::routes_skills::sync_plugins(s).await?;
    if let Some(old) = previous {
        clean_old(s.db.data_dir(), &old, &index);
    }
    Ok(ok(json!({"plugin":index.get(&id)?.view("",available)})))
}

pub(super) async fn upload(
    State(s): State<AppState>,
    account: Identity,
    request: Request,
) -> ApiResult<Value> {
    let actor = Actor::admin(&s, account)?;
    let multipart = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    let mut filename = String::new();
    let bytes = if multipart {
        let mut form = Multipart::from_request(request, &s)
            .await
            .map_err(|_| invalid())?;
        let mut data = None;
        while let Some(field) = form.next_field().await.map_err(|_| invalid())? {
            match field.name() {
                Some("file") if data.is_none() => {
                    filename = field.file_name().unwrap_or_default().to_string();
                    data = Some(field.bytes().await.map_err(|_| invalid())?);
                }
                Some("registry") => {
                    market::SourceRegistry::new(&field.text().await.map_err(|_| invalid())?)?;
                }
                _ => return Err(invalid().into()),
            }
        }
        data.ok_or_else(invalid)?
    } else {
        to_bytes(request.into_body(), MAX_UPLOAD)
            .await
            .map_err(|_| invalid())?
    };
    if bytes.is_empty() || bytes.len() > MAX_UPLOAD {
        return Err(invalid().into());
    }
    let source = tokio::task::spawn_blocking(move || -> Result<Source> {
        if filename.to_ascii_lowercase().ends_with(".tgz") || bytes.starts_with(&[0x1f, 0x8b]) {
            Ok(Source {
                files: Files::tar(&bytes, "")?,
                blob: bytes.to_vec(),
                file_name: filename,
                spec: String::new(),
                name: String::new(),
                version: String::new(),
            })
        } else {
            Ok(Source {
                files: Files::zip(&bytes)?,
                blob: bytes.to_vec(),
                file_name: filename,
                spec: String::new(),
                name: String::new(),
                version: String::new(),
            })
        }
    })
    .await
    .map_err(AppError::internal)??;
    install(&s, &actor, source, None).await
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Input {
    source: String,
    registry: String,
    expected_revision: Option<String>,
}
pub(super) async fn fetch(
    State(s): State<AppState>,
    account: Identity,
    Json(q): Json<Input>,
) -> ApiResult<Value> {
    let actor = Actor::admin(&s, account)?;
    ready(&s).await?;
    let source = market::SourceRegistry::new(&q.registry)?
        .download(&s, &q.source)
        .await?;
    install(&s, &actor, source, None).await
}
pub(super) async fn update(
    State(s): State<AppState>,
    account: Identity,
    Path(id): Path<String>,
    Json(q): Json<Input>,
) -> ApiResult<Value> {
    let actor = Actor::admin(&s, account)?;
    ready(&s).await?;
    let old = Index::load(&s.db).await?.get(&id)?.clone();
    if q.expected_revision
        .as_ref()
        .is_some_and(|revision| revision != &old.package_sha256)
    {
        return Err(err(
            409,
            "plugin_update_conflict",
            "待更新插件已变更，请刷新后重新确认",
        )
        .into());
    }
    if old.retired || old.source != "package" || old.package_spec.is_empty() {
        return Err(err(409, "plugin_update_unsupported", "此插件没有在线更新来源").into());
    }
    let spec = market::npm_spec(&old.package_spec)
        .map(|(name, _)| name)
        .unwrap_or(&old.package_spec);
    let source = market::SourceRegistry::new(&q.registry)?
        .download(&s, spec)
        .await?;
    install(&s, &actor, source, Some(old)).await
}

pub(super) async fn uninstall(
    State(s): State<AppState>,
    account: Identity,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let actor = Actor::admin(&s, account)?;
    ready(&s).await?;
    let _guard = s.plugin_registry.lock_changes().await;
    let mut index = Index::load(&s.db).await?;
    let old = index.records.remove(&id).ok_or_else(missing)?;
    if old.trusted() {
        return Err(reserved().into());
    }
    index.removed = Some(id.clone());
    index
        .publish(&s.db, &s.plugin_registry, bundled(&s), &actor.id)
        .await?;
    crate::routes_skills::sync_plugins(&s).await?;
    clean_old(s.db.data_dir(), &old, &index);
    Ok(ok(json!({"id":id,"deleted":true})))
}
