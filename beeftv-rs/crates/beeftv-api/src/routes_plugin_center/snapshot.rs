use super::archive::{self, Files, MAX_UPLOAD};
use super::*;
use beeftv_providers::{
    plugin_runtime::{
        PluginCatalog, PluginSkillPackage, ProtocolEngine, ProtocolPlugin, ProtocolPluginManifest,
    },
    plugin_v2::parse_v2_manifest_providers,
};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

pub(super) struct Index {
    previous: Option<String>,
    pub records: BTreeMap<String, Record>,
    pub platform: BTreeMap<String, bool>,
    changes: BTreeMap<String, bool>,
    migrated: bool,
    pub reset: Option<String>,
    pub removed: Option<String>,
}

impl Record {
    pub fn skill_package(&self) -> Option<PluginSkillPackage> {
        (!self.skill_dirs.is_empty()).then(|| PluginSkillPackage {
            id: self.id.clone(),
            name: self.name().to_owned(),
            version: self.version().to_owned(),
            skill_dirs: self.skill_dirs.clone(),
        })
    }
}

pub(super) fn directory(parent: &Path, name: &str) -> Result<PathBuf> {
    archive::relative(name)?;
    if name.contains('/') || !archive::regular(parent)?.is_dir() {
        return Err(invalid());
    }
    let path = parent.join(name);
    if matches!(fs::symlink_metadata(&path),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        fs::create_dir(&path).map_err(AppError::internal)?;
    }
    if !archive::regular(&path)?.is_dir() {
        return Err(invalid());
    }
    path.canonicalize().map_err(AppError::internal)
}

pub(super) fn save_blob(data: &Path, bytes: &[u8]) -> Result<(String, bool)> {
    let root = directory(data, "plugin-packages")?;
    let name = format!("{}.{}", archive::hash(bytes), archive::extension(bytes));
    let path = root.join(&name);
    if fs::symlink_metadata(&path).is_ok() {
        if archive::read(&root, &name, archive::MAX_PACKAGE)? != bytes {
            return Err(invalid());
        }
        return Ok((name, false));
    }
    let tmp = root.join(format!(".stage-{}", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut file = File::create_new(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(tmp);
        return Err(AppError::internal(e));
    }
    Ok((name, true))
}

pub(super) fn blob(data: &Path, r: &Record) -> Result<Vec<u8>> {
    if r.package_path.is_empty() {
        return Err(err(404, "plugin_package_missing", "此插件没有可下载的归档"));
    }
    let bytes = archive::read(
        &directory(data, "plugin-packages")?,
        restore::blob_name(r)?,
        archive::MAX_PACKAGE,
    )
    .map_err(|_| err(404, "plugin_package_missing", "归档不存在"))?;
    if archive::hash(&bytes) != r.package_sha256 {
        return Err(err(409, "plugin_package_changed", "插件包校验未通过"));
    }
    Ok(bytes)
}

fn raw_builtin(p: &ProtocolPlugin) -> Value {
    if let Some(raw) = &p.raw_manifest
        && raw.get("contributes").is_some()
    {
        return raw.clone();
    }
    let m = &p.manifest;
    let kind = if m.kind == "video" {
        "video"
    } else if m.kind == "audio" {
        "audio"
    } else {
        "image"
    };
    json!({"apiVersion":"beeftv.plugin/v2","id":m.id,"name":m.name,"version":m.version,
        "description":m.name, "permissions":["generation.run","media.read"],
        "contributes":{"providers":[{"id":m.id,"label":m.name,"capabilities":[kind],
          "scopes":["admin.system-channel","user.custom-channel","canvas","creation"],
          "create":{"method":"POST","path":if kind=="video"{"/videos/generations"}else{"/images/generations"}},
          "response":{"resultKind":kind}}]}})
}

pub(super) fn load_declarative(r: &Record) -> Result<Vec<ProtocolPlugin>> {
    let mut m = r.manifest.clone();
    let active: Vec<_> = r
        .providers()
        .iter()
        .filter(|p| strval(&p["module"]).is_empty())
        .collect();
    m["contributes"]["providers"] = json!(active);
    let parsed = parse_v2_manifest_providers(&m.to_string()).map_err(|_| invalid())?;
    Ok(parsed
        .into_iter()
        .map(|(name, version, spec)| {
            let manifest = ProtocolPluginManifest {
                id: spec.id.clone(),
                name,
                version,
                kind: spec.primary_kind(),
                entry: "declarative-v2".into(),
                builtin: false,
            };
            ProtocolPlugin {
                manifest,
                engine: ProtocolEngine::DeclarativeV2(Box::new(spec)),
                raw_manifest: Some(r.manifest.clone()),
            }
        })
        .collect())
}

fn legacy_script(dir: &Path, manifest: &Value) -> Result<ProtocolPlugin> {
    let mut m: ProtocolPluginManifest =
        serde_json::from_value(manifest.clone()).map_err(|_| invalid())?;
    if !valid_id(&m.id) || !m.entry.ends_with(".js") {
        return Err(invalid());
    }
    m.builtin = false;
    let source =
        String::from_utf8(archive::read(dir, &m.entry, 2 << 20)?).map_err(|_| invalid())?;
    Ok(ProtocolPlugin {
        manifest: m,
        engine: ProtocolEngine::QuickJs(source),
        raw_manifest: None,
    })
}

impl Index {
    pub async fn load(db: &Database) -> Result<Self> {
        let previous = repo::get_system_setting(db.pool(), repo_plugins::REGISTRY)
            .await
            .map_err(db_error)?;
        let bytes: std::borrow::Cow<'_, [u8]> = match previous.as_deref() {
            Some(raw) => raw.as_bytes().into(),
            None if fs::symlink_metadata(db.data_dir().join("plugin_registry.json")).is_ok() => {
                archive::read(db.data_dir(), "plugin_registry.json", 64 << 20)?.into()
            }
            None => b"[]".as_slice().into(),
        };
        let saved: Vec<Record> = serde_json::from_slice(&bytes)
            .map_err(|_| err(500, "plugin_registry_invalid", "无法读取插件注册表"))?;
        let mut records = BTreeMap::new();
        for mut r in saved {
            if !valid_id(&r.id) || records.contains_key(&r.id) || r.id != strval(&r.manifest["id"])
            {
                return Err(err(
                    500,
                    "plugin_registry_invalid",
                    "插件注册表含重复或不一致的 ID",
                ));
            }
            r.load_error = safe_error(&r.load_error);
            r.file_name = file_name(&r.file_name).to_owned();
            if normalize(&mut r.manifest).is_err() {
                r.load_error = "已保存插件的清单无效".into();
            }
            records.insert(r.id.clone(), r);
        }
        Ok(Self {
            previous,
            records,
            platform: repo_plugins::platform(db.pool()).await.map_err(db_error)?,
            changes: BTreeMap::new(),
            migrated: false,
            reset: None,
            removed: None,
        })
    }

    pub fn set_platform(&mut self, id: &str, on: bool) {
        self.platform.insert(id.into(), on);
        self.changes.insert(id.into(), on);
    }
    pub fn get(&self, id: &str) -> Result<&Record> {
        self.records.get(id).ok_or_else(missing)
    }
    pub fn upsert(&mut self, mut r: Record, boot: bool) -> Result<()> {
        if let Some(original) = self.records.get(&r.id) {
            if !boot && original.trusted() {
                return Err(reserved());
            }
            r.installed_at = original.installed_at.clone();
            r.manifest["enabled"] = json!(original.enabled());
            if boot {
                r.load_error = original.load_error.clone();
                if r.package_sha256 == original.package_sha256 {
                    r.updated_at = original.updated_at.clone();
                }
            }
        } else {
            r.manifest["enabled"] = json!(true);
        }
        self.records.insert(r.id.clone(), r);
        Ok(())
    }

    fn scan_shipped(
        &mut self,
        db: &Database,
        registry: &PluginRegistry,
        bundled: &Path,
    ) -> Result<()> {
        let mut shipped = BTreeSet::new();
        let mut scan = vec![];
        if !bundled.as_os_str().is_empty() && fs::symlink_metadata(bundled).is_ok() {
            if !archive::regular(bundled)?.is_dir() {
                return Err(invalid());
            }
            for file in fs::read_dir(bundled).map_err(AppError::internal)? {
                let file = file.map_err(AppError::internal)?;
                if archive::regular(&file.path()).is_err() {
                    continue;
                }
                scan.push(file.path());
            }
        }
        scan.sort();
        for path in scan {
            let basename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let record = if BUNDLED.contains(&basename)
                && archive::regular(&path.join("package.json")).is_ok_and(|m| m.is_file())
            {
                let dir = path.canonicalize().map_err(AppError::internal)?;
                let files = Files::read_dir(&dir)?;
                let (manifest, skills) = files.descriptor(true)?;
                let mut r = Record::new(manifest, "official", files.digest())?;
                if r.id != basename {
                    return Err(invalid());
                }
                r.package_dir = dir.to_string_lossy().into_owned();
                r.package_spec = basename.to_string();
                r.skill_dirs = skills.iter().map(|s| dir.join(s)).collect();
                r
            } else if archive::regular(&path.join("manifest.json")).is_ok_and(|m| m.is_file())
                || basename.ends_with(".beeftv-plugin")
            {
                let (manifest, bytes) = if path.is_dir() {
                    let raw = archive::read(&path, "manifest.json", 512 << 10)?;
                    let m = archive::json_file(&raw)?;
                    if m["apiVersion"].is_null() {
                        continue;
                    }
                    (m, archive::manifest_zip(&raw)?)
                } else {
                    let bytes = archive::read(bundled, basename, MAX_UPLOAD)?;
                    let (m, _) = Files::zip(&bytes)?.descriptor(false)?;
                    (m, bytes)
                };
                let mut r = Record::new(manifest, "official", archive::hash(&bytes))?;
                r.file_name = format!("{}.beeftv-plugin", r.id);
                r.package_path = save_blob(db.data_dir(), &bytes)?.0;
                r
            } else {
                continue;
            };
            shipped.insert(record.id.clone());
            self.upsert(record, true)?;
        }
        for p in registry.original_protocols().values() {
            let manifest = raw_builtin(p);
            let id = strval(&manifest["id"]);
            if shipped.insert(id.to_owned()) {
                let r = Record::new(
                    manifest.clone(),
                    "system",
                    archive::hash(manifest.to_string().as_bytes()),
                )?;
                self.upsert(r, true)?;
            }
        }
        let merged: BTreeSet<String> = self
            .records
            .values()
            .filter(|r| shipped.contains(&r.id))
            .flat_map(Record::all_ids)
            .map(str::to_string)
            .collect();
        self.records.retain(|_, r| {
            if r.trusted() && !shipped.contains(&r.id) {
                if !r.providers().is_empty()
                    && r.providers()
                        .iter()
                        .all(|p| merged.contains(strval(&p["id"])))
                {
                    return false;
                }
                r.retired = true;
            }
            true
        });
        Ok(())
    }

    fn migrate_local(&mut self, db: &Database) -> Result<()> {
        let root = directory(db.data_dir(), "plugins")?;
        if self.previous.is_some() {
            return Ok(());
        }
        for entry in fs::read_dir(&root).map_err(AppError::internal)? {
            let dir = entry.map_err(AppError::internal)?.path();
            if !archive::regular(&dir).is_ok_and(|meta| meta.is_dir())
                || !archive::regular(&dir.join("manifest.json")).is_ok_and(|m| m.is_file())
            {
                continue;
            }
            let raw = archive::json_file(&archive::read(&dir, "manifest.json", 512 << 10)?)?;
            let id = strval(&raw["id"]);
            if !valid_id(id)
                || dir.file_name().and_then(|s| s.to_str()) != Some(id)
                || self.records.contains_key(id)
                || APPLICATIONS.contains(&id)
            {
                continue;
            }
            let mut manifest = if raw["apiVersion"].is_null() {
                let legacy = legacy_script(&dir, &raw)?;
                let mut manifest = raw_builtin(&legacy);
                manifest["entry"] = json!(legacy.manifest.entry);
                manifest
            } else {
                raw
            };
            manifest["enabled"] = json!(true);
            let mut record = Record::new(manifest, "package", Files::read_dir(&dir)?.digest())?;
            record.package_dir = dir.to_string_lossy().into_owned();
            self.records.insert(record.id.clone(), record);
        }
        Ok(())
    }

    pub async fn initialize(
        &mut self,
        db: &Database,
        registry: &PluginRegistry,
        bundled: &Path,
    ) -> Result<()> {
        self.scan_shipped(db, registry, bundled)?;
        self.migrate_local(db)?;
        if let Some(raw) = repo::get_system_setting(db.pool(), repo_plugins::LEGACY_DISABLED)
            .await
            .map_err(db_error)?
        {
            let disabled: BTreeSet<String> = serde_json::from_str(&raw).map_err(|_| invalid())?;
            let ids: Vec<_> = self
                .records
                .values()
                .filter(|r| r.all_ids().iter().any(|id| disabled.contains(*id)))
                .map(|r| r.id.clone())
                .chain(
                    disabled
                        .iter()
                        .filter(|id| APPLICATIONS.contains(&id.as_str()))
                        .cloned(),
                )
                .collect();
            for id in ids {
                self.set_platform(&id, false);
                if let Some(r) = self.records.get_mut(&id) {
                    r.manifest["enabled"] = json!(false);
                }
            }
            self.migrated = true;
        }
        for r in self.records.values_mut() {
            if restore::reconcile(db.data_dir(), bundled, r, true).is_err() {
                r.skill_dirs.clear();
                r.load_error = "插件包缺失或内容已变化，请重新安装".into();
                continue;
            }
            if r.load_error.is_empty()
                && let Some(package) = r.skill_package()
                && crate::routes_skills::validate_plugin(package)
                    .await
                    .is_err()
            {
                r.load_error = "插件内技能格式无效，请检查后重新安装".into();
            }
        }
        Ok(())
    }

    fn compile(
        &self,
        db: &Database,
        registry: &PluginRegistry,
        bundled: &Path,
    ) -> Result<PluginCatalog> {
        let mut next = PluginCatalog::default();
        let original = registry.original_protocols();
        let mut owners = BTreeMap::new();
        for r in self.records.values() {
            next.declare(&r.id, r.all_ids(), r.user_scoped());
            for key in r.all_ids() {
                if let Some(owner) = owners.insert(key, &r.id)
                    && owner != &r.id
                {
                    return Err(err(
                        409,
                        "plugin_provider_conflict",
                        "协议 ID 或别名已被其他插件使用",
                    ));
                }
            }
            let enabled = r.enabled()
                && self.platform.get(&r.id).copied().unwrap_or(true)
                && r.load_error.is_empty();
            if !enabled {
                for key in r.all_ids() {
                    next.block(key, "插件已停用或加载失败");
                }
            }
            if !r.load_error.is_empty() {
                continue;
            }
            if enabled && let Some(package) = r.skill_package() {
                next.add_skills(package);
            }
            if !r.manifest["entry"].is_null() && !r.package_dir.is_empty() {
                if !enabled {
                    continue;
                }
                let dir = restore::package_dir(db.data_dir(), bundled, r)?;
                next.insert(legacy_script(&dir, &r.manifest)?);
                continue;
            }
            for p in r.providers() {
                let id = strval(&p["id"]);
                if !strval(&p["module"]).is_empty() {
                    next.block(id, "此生成接口依赖本机 Node 模块，当前运行环境不支持");
                }
                for alias in items(&p["legacyAliases"]) {
                    next.alias(strval(alias), id);
                }
            }
            for p in load_declarative(r)? {
                if r.source == "system"
                    && let Some(original) = original.get(&p.manifest.id)
                {
                    next.insert(original.clone());
                } else {
                    next.insert(p);
                }
            }
            if r.id == "openai-images" && r.providers().iter().any(|p| p["id"] == "openai-image") {
                next.alias("openai-images", "openai-image");
            }
        }
        Ok(next)
    }

    pub async fn publish(
        &self,
        db: &Database,
        registry: &PluginRegistry,
        bundled: PathBuf,
        actor: &str,
    ) -> Result<()> {
        let mut next = self.compile(db, registry, &bundled)?;
        for (user, id, revision) in repo_plugins::blocked_users(db.pool())
            .await
            .map_err(db_error)?
        {
            let Some(r) = self.records.get(&id) else {
                continue;
            };
            let blocked = match revision {
                None => r.user_scoped(),
                Some(rev) => self.reset.as_ref() != Some(&id) && rev == r.package_sha256,
            };
            if blocked {
                next.set_blocked(&user, &id, true);
            }
        }
        let raw = serde_json::to_string(&self.records.values().collect::<Vec<_>>())
            .map_err(AppError::internal)?;
        if self.previous.as_deref() != Some(&raw)
            || !self.changes.is_empty()
            || self.removed.is_some()
            || self.reset.is_some()
            || self.migrated
        {
            repo_plugins::commit(
                db.pool(),
                repo_plugins::Change {
                    expected: self.previous.as_deref(),
                    next: &raw,
                    actor,
                    switches: &self.changes,
                    remove: self.removed.as_deref(),
                    reset_errors: self.reset.as_deref(),
                    migrated_disabled: self.migrated,
                },
            )
            .await
            .map_err(db_error)?;
        }
        registry.publish(next, bundled);
        Ok(())
    }
}
