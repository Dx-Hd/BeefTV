//! 插件列表、执行和技能同步共用同一份不可分割的运行时快照。
use super::{ProtocolEngine, ProtocolPlugin, ProtocolPluginManifest};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, OnceLock, RwLock},
};
use tokio::sync::{Mutex, MutexGuard};

#[derive(Clone, Debug)]
pub struct PluginSkillPackage {
    pub id: String,
    pub name: String,
    pub version: String,
    pub skill_dirs: Vec<PathBuf>,
}

#[derive(Default)]
pub struct PluginCatalog {
    protocols: BTreeMap<String, ProtocolPlugin>,
    aliases: BTreeMap<String, String>,
    unavailable: BTreeMap<String, String>,
    skills: Vec<PluginSkillPackage>,
    owners: BTreeMap<String, String>,
    personal: BTreeSet<String>,
    blocked: BTreeMap<String, BTreeSet<String>>,
}

impl PluginCatalog {
    pub fn insert(&mut self, plugin: ProtocolPlugin) {
        self.protocols.insert(plugin.manifest.id.clone(), plugin);
    }

    pub fn alias(&mut self, alias: &str, id: &str) {
        if !alias.is_empty() && alias != id {
            self.aliases.insert(alias.to_owned(), id.to_owned());
        }
    }

    pub fn block(&mut self, id: &str, reason: &str) {
        self.unavailable.insert(id.to_owned(), reason.to_owned());
    }

    pub fn add_skills(&mut self, package: PluginSkillPackage) {
        self.skills.push(package);
    }

    pub fn declare(&mut self, id: &str, keys: Vec<&str>, personal: bool) {
        if personal {
            self.personal.insert(id.to_owned());
        }
        for key in keys {
            self.owners.insert(key.to_owned(), id.to_owned());
        }
    }

    pub fn set_blocked(&mut self, user: &str, id: &str, blocked: bool) {
        if blocked {
            self.blocked
                .entry(user.to_owned())
                .or_default()
                .insert(id.to_owned());
        } else if let Some(hidden) = self.blocked.get_mut(user) {
            hidden.remove(id);
        }
    }

    fn user_blocked(&self, user: &str, id: &str) -> bool {
        let owner = self
            .owners
            .get(self.resolve(id))
            .map(String::as_str)
            .unwrap_or(id);
        (user.is_empty() && self.personal.contains(owner))
            || self
                .blocked
                .get(user)
                .is_some_and(|hidden| hidden.contains(owner))
    }

    fn resolve<'a>(&'a self, id: &'a str) -> &'a str {
        if let Some(canonical) = self.aliases.get(id) {
            return canonical;
        }
        // 仅当没有官方声明时才使用内置引擎，停用的声明不能被回退逻辑绕过。
        if id == "openai-image"
            && !self.protocols.contains_key(id)
            && !self.unavailable.contains_key(id)
        {
            return "openai-images";
        }
        id
    }

    fn reason(&self, user: &str, id: &str) -> Option<&str> {
        use crate::text_protocol::Protocol;
        if !self.protocols.contains_key(id)
            && let Some(protocol) = Protocol::resolve(id)
        {
            let canonical = match protocol {
                Protocol::Chat => "chat-completion",
                Protocol::Responses => "openai-response",
                Protocol::Claude => "claude-api",
                Protocol::Gemini => "gemini-generate-content",
            };
            if let Some(reason) = self.unavailable.get(canonical) {
                return Some(reason);
            }
            if self.user_blocked(user, canonical) {
                return Some("当前账号未启用该插件");
            }
        }
        if self.user_blocked(user, id) {
            return Some("当前账号未启用该插件");
        }
        self.unavailable
            .get(id)
            .or_else(|| self.unavailable.get(self.resolve(id)))
            .map(String::as_str)
    }
}

#[derive(Default)]
struct Live {
    // 宿主预先登记的内置脚本不会被安装包改写。
    builtins: BTreeMap<String, ProtocolPlugin>,
    current: PluginCatalog,
    bundled_dir: Option<PathBuf>,
    revision: u64,
}

#[derive(Clone)]
pub struct PluginRegistry {
    live: Arc<RwLock<Live>>,
    mutations: Arc<Mutex<()>>,
    user: Arc<OnceLock<String>>,
}

impl PluginRegistry {
    pub(super) fn empty() -> Self {
        Self {
            live: Default::default(),
            mutations: Default::default(),
            user: Default::default(),
        }
    }

    pub async fn lock_changes(&self) -> MutexGuard<'_, ()> {
        self.mutations.lock().await
    }

    fn user(&self) -> &str {
        self.user.get().map(String::as_str).unwrap_or_default()
    }
    pub fn for_user(&self, id: &str) -> Self {
        let next = Self {
            user: Default::default(),
            ..self.clone()
        };
        if !id.trim().is_empty() {
            let _ = next.user.set(id.to_owned());
        }
        next
    }

    /// 首次注册时，已经持有根工作区句柄的 Worker 同时取得同一身份。
    pub fn bind_primary_once(&self, id: &str) -> bool {
        let mut guard = self.live.write().unwrap_or_else(|p| p.into_inner());
        if id.trim().is_empty() || self.user.set(id.to_owned()).is_err() {
            return false;
        }
        guard.revision = guard.revision.wrapping_add(1);
        true
    }
    pub fn set_blocked(&self, user: &str, id: &str, blocked: bool) {
        let mut guard = self.live.write().unwrap_or_else(|p| p.into_inner());
        guard.current.set_blocked(user, id, blocked);
        guard.revision = guard.revision.wrapping_add(1);
    }

    pub fn bundled_dir(&self) -> Option<PathBuf> {
        self.live.read().ok()?.bundled_dir.clone()
    }

    pub fn publish(&self, next: PluginCatalog, bundled_dir: PathBuf) {
        let mut guard = self
            .live
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.current = next;
        guard.bundled_dir = Some(bundled_dir);
        guard.revision = guard.revision.wrapping_add(1);
    }

    pub fn register(&self, plugin: ProtocolPlugin) {
        let mut guard = self.live.write().unwrap_or_else(|p| p.into_inner());
        guard
            .builtins
            .insert(plugin.manifest.id.clone(), plugin.clone());
        guard.current.insert(plugin);
    }

    pub fn original_protocols(&self) -> BTreeMap<String, ProtocolPlugin> {
        self.live
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .builtins
            .clone()
    }

    pub fn blocked_reason(&self, id: &str) -> Option<String> {
        self.live
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .current
            .reason(self.user(), id.trim())
            .map(str::to_owned)
    }

    pub fn get(&self, id: &str) -> Option<ProtocolPlugin> {
        let guard = self.live.read().ok()?;
        let snapshot = &guard.current;
        let id = id.trim();
        if snapshot.reason(self.user(), id).is_some() {
            return None;
        }
        snapshot.protocols.get(snapshot.resolve(id)).cloned()
    }

    /// 固定一次调用所用的引擎，避免数据库核验期间协议被替换。返回的摘要不包含调用凭据。
    pub fn pin_media(
        &self,
        id: &str,
        target: &str,
        kind: &str,
        model: &str,
    ) -> Option<(Self, String, bool)> {
        let guard = self.live.read().ok()?;
        let selected = guard.current.protocols.get(guard.current.resolve(id))?;
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&(&selected.manifest, target, kind, model)).ok()?);
        match &selected.engine {
            ProtocolEngine::QuickJs(js) => digest.update(js.as_bytes()),
            ProtocolEngine::DeclarativeV2(spec) => digest.update(serde_json::to_vec(spec).ok()?),
        }
        let pinned = Self::empty();
        let mut snapshot = PluginCatalog::default();
        snapshot.alias(id, &selected.manifest.id);
        snapshot.insert(selected.clone());
        pinned.publish(snapshot, PathBuf::new());
        Some((
            pinned,
            hex::encode(digest.finalize()),
            guard.current.reason(self.user(), id).is_none(),
        ))
    }

    pub fn skill_packages(&self) -> Vec<PluginSkillPackage> {
        self.skill_snapshot().1
    }

    pub fn skill_revision(&self) -> u64 {
        self.live.read().unwrap_or_else(|p| p.into_inner()).revision
    }

    pub fn skill_snapshot(&self) -> (u64, Vec<PluginSkillPackage>) {
        let guard = self.live.read().unwrap_or_else(|p| p.into_inner());
        (
            guard.revision,
            guard
                .current
                .skills
                .iter()
                .filter(|p| !guard.current.user_blocked(self.user(), &p.id))
                .cloned()
                .collect(),
        )
    }

    pub fn list_manifests(&self) -> Vec<ProtocolPluginManifest> {
        let guard = self.live.read().unwrap_or_else(|p| p.into_inner());
        guard
            .current
            .protocols
            .iter()
            .filter(|(id, _)| guard.current.reason(self.user(), id).is_none())
            .map(|(_, p)| p.manifest.clone())
            .collect()
    }

    pub fn list_plugins(&self) -> Vec<ProtocolPlugin> {
        let guard = self.live.read().unwrap_or_else(|p| p.into_inner());
        guard
            .current
            .protocols
            .iter()
            .filter(|(id, _)| guard.current.reason(self.user(), id).is_none())
            .map(|(_, p)| p.clone())
            .collect()
    }
}
