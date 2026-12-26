use super::*;
use beeftv_providers::plugin_runtime::PluginSkillPackage;
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path as FsPath, PathBuf},
};
use tokio::sync::Mutex;

fn invalid() -> AppError {
    AppError::bad_request("插件技能目录无效、包含链接或无法读取")
}

fn entry(path: &FsPath) -> Result<bool, AppError> {
    match fs::symlink_metadata(path.join("SKILL.md")) {
        Ok(m) if m.is_file() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(invalid()),
    }
}
fn children(dir: &FsPath) -> Result<Vec<PathBuf>, AppError> {
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir()) {
        return Err(invalid());
    }
    let mut paths = Vec::new();
    for child in fs::read_dir(dir).map_err(|_| invalid())? {
        let child = child.map_err(|_| invalid())?;
        let name = child.file_name();
        if matches!(
            name.to_str(),
            Some(".git" | "node_modules" | "__MACOSX" | ".DS_Store")
        ) {
            continue;
        }
        let kind = child.file_type().map_err(|_| invalid())?;
        if !kind.is_file() && !kind.is_dir() {
            return Err(invalid());
        }
        paths.push(child.path());
    }
    paths.sort();
    Ok(paths)
}

fn read_directory(path: &FsPath, total: &mut u64) -> Result<skills::Files, AppError> {
    let root = path.canonicalize().map_err(|_| invalid())?;
    let mut pending = vec![root.clone()];
    let mut files = skills::Files::new();
    while let Some(dir) = pending.pop() {
        for child in children(&dir)? {
            if child.canonicalize().map_err(|_| invalid())? != child {
                return Err(invalid());
            }
            let relative = child
                .strip_prefix(&root)
                .map_err(|_| invalid())?
                .to_str()
                .ok_or_else(invalid)?
                .replace('\\', "/");
            if !package::valid_path(&relative) {
                return Err(invalid());
            }
            if child.is_dir() {
                pending.push(child);
                continue;
            }
            let mut bytes = Vec::new();
            fs::File::open(child)
                .map_err(|_| invalid())?
                .take(package::MAX_PACKAGE - *total + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| invalid())?;
            *total += bytes.len() as u64;
            if *total > package::MAX_PACKAGE || files.len() >= MAX_FILES {
                return Err(invalid());
            }
            files.insert(relative, bytes);
        }
    }
    Ok(files)
}

fn discover(packages: Vec<PluginSkillPackage>) -> Result<Vec<skills::Plugin>, AppError> {
    let mut out = Vec::new();
    let mut total = 0;
    for p in packages {
        if p.id.trim().is_empty() {
            return Err(invalid());
        }
        let mut seen = HashSet::new();
        let mut slugs = HashSet::new();
        let mut roots = Vec::new();
        for dir in p.skill_dirs {
            if !fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
                return Err(invalid());
            }
            if entry(&dir)? {
                roots.push(dir);
            } else {
                for child in children(&dir)? {
                    if child.is_dir() && entry(&child)? {
                        roots.push(child)
                    }
                }
            }
        }
        let author = if p.name.trim().is_empty() {
            &p.id
        } else {
            &p.name
        };
        for path in roots {
            if !seen.insert(path.canonicalize().map_err(|_| invalid())?) {
                continue;
            }
            let slug = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(invalid)?;
            let files = read_directory(&path, &mut total)?;
            if !slugs.insert(slug.to_lowercase()) {
                return Err(AppError::bad_request("插件中的技能目录名称重复"));
            }
            let meta = metadata::parse(files.get("SKILL.md").ok_or_else(invalid)?)?;
            let version = [p.version.trim(), &meta.version, "1.0.0"]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            out.push(skills::Plugin {
                plugin_id: p.id.clone(),
                author: author.clone(),
                slug: slug.into(),
                version: version.into(),
                name: if meta.name.is_empty() {
                    slug.into()
                } else {
                    meta.name
                },
                description: if meta.description.is_empty() {
                    format!("{author} 插件技能")
                } else {
                    meta.description
                },
                files,
            });
        }
    }
    Ok(out)
}

pub(crate) async fn validate_plugin(package: PluginSkillPackage) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        for plugin in discover(vec![package])? {
            beeftv_db::repo_skill_context::publication::manifest(&plugin.files).map_err(error)?;
        }
        Ok(())
    })
    .await
    .map_err(AppError::internal)?
}

// 只串行化完整快照的读取和提交，避免两个并发插件变更最后写回更旧的状态。
static SYNC: Mutex<()> = Mutex::const_new(());
async fn apply(s: &AppState) -> Result<u64, AppError> {
    let _guard = SYNC.lock().await;
    let (version, packages) = s.plugin_registry.skill_snapshot();
    let plugins = tokio::task::spawn_blocking(move || discover(packages))
        .await
        .map_err(AppError::internal)??;
    skills::sync_plugins(&s.db, &s.workspace_id, plugins)
        .await
        .map_err(error)?;
    Ok(version)
}
pub(crate) async fn sync_plugins(s: &AppState) -> Result<(), AppError> {
    apply(s).await.map(|_| ())
}

// 只在当前工作区路由内记住已同步的注册表版本。注册表已按账号过滤，不能跨账号复用结果。
#[derive(Clone)]
pub(crate) struct SkillSync {
    state: AppState,
    revision: std::sync::Arc<Mutex<Option<u64>>>,
}
impl SkillSync {
    pub(crate) fn new(s: &AppState) -> Self {
        Self {
            state: s.clone(),
            revision: Default::default(),
        }
    }
    pub(crate) async fn refresh(&self) -> Result<(), AppError> {
        let mut seen = self.revision.lock().await;
        if *seen != Some(self.state.plugin_registry.skill_revision()) {
            *seen = Some(apply(&self.state).await?);
            if *seen != Some(self.state.plugin_registry.skill_revision()) {
                return Err(AppError::conflict("插件正在更新，请重试"));
            }
        }
        Ok(())
    }
}

pub(crate) async fn refresh_plugins(
    State(sync): State<SkillSync>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, crate::ApiError> {
    let path = req.uri().path().trim_end_matches('/');
    let in_scope = |prefix: &str| {
        path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|tail| tail.starts_with('/'))
    };
    if [
        "/skills",
        "/assistant",
        "/ops",
        "/creation",
        "/team/skills",
        "/team/assistant",
    ]
    .into_iter()
    .any(in_scope)
        || req.method() == Method::POST
            && [
                "/team/generation",
                "/team/text-generation",
                "/team/storyboard-generation",
            ]
            .into_iter()
            .any(in_scope)
            && (path.ends_with("/quote") || path.ends_with("/submit"))
    {
        sync.refresh().await?;
    }
    Ok(next.run(req).await)
}
