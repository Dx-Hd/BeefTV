//! 账号与工作区作用域由受保护的 server 在构造 worker 时注入，不接受任务正文覆盖。
mod settings;
mod source;
mod sync;
pub(super) mod video;
pub use settings::Update;

use beeftv_core::{AppError, ErrorReason, password::sha256_hex};
use beeftv_db::{Database, DbError, models::ResourceRow, repo, repo_ark_private_assets as db};
use beeftv_providers::ark_private_assets::{Control, Endpoint, Review, Settings, valid_id};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type Result<T> = std::result::Result<T, AppError>;
fn error(reason: &str, message: &str) -> AppError {
    AppError::bad_request(message).with_reason(ErrorReason::Custom(reason.into()))
}
fn missing() -> AppError {
    AppError::not_found("素材不存在或无权访问")
}
fn stale() -> AppError {
    AppError::conflict("方舟素材或关联权限已变化，请重新核对")
}
fn db_error(e: DbError) -> AppError {
    match e {
        DbError::NotFound(_) | DbError::Forbidden(_) => missing(),
        DbError::Conflict(_) => stale(),
        _ => AppError::internal(e),
    }
}

#[derive(Clone)]
struct Workspace {
    db: Database,
    account: Option<String>,
}
struct Site {
    primary: Database,
    workspaces: RwLock<HashMap<String, Workspace>>,
    locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
}
#[derive(Clone)]
pub struct Host {
    site: Arc<Site>,
    locator: String,
}
struct Session {
    owner: String,
    actor: String,
    task_id: String,
    workspace: Workspace,
    config: Settings,
    endpoint: Endpoint,
    scope: String,
}
impl Session {
    fn control(&self) -> Control<'_> {
        Control {
            settings: &self.config,
            endpoint: &self.endpoint,
        }
    }
}
impl Host {
    pub(super) fn new(db: Database) -> Self {
        let locator = sha256_hex("ark-primary-workspace");
        let workspace = Workspace {
            db: db.clone(),
            account: None,
        };
        let site = Site {
            primary: db,
            workspaces: RwLock::new(HashMap::from([(locator.clone(), workspace)])),
            locks: Default::default(),
        };
        Self {
            site: Arc::new(site),
            locator,
        }
    }
    pub(super) fn peer(&self, db: &Database, id: &str) -> Option<Self> {
        if id.trim().is_empty() {
            return None;
        }
        let expected = self
            .site
            .primary
            .data_dir()
            .join("personal-workspaces")
            .join(sha256_hex(id));
        if db.data_dir() != expected || expected.is_symlink() || expected.parent()?.is_symlink() {
            return None;
        }
        let locator = sha256_hex(&format!("ark-personal-workspace:{id}"));
        self.site.workspaces.write().ok()?.insert(
            locator.clone(),
            Workspace {
                db: db.clone(),
                account: Some(id.into()),
            },
        );
        Some(Self {
            site: self.site.clone(),
            locator,
        })
    }
    fn workspace(&self) -> Result<Workspace> {
        self.site
            .workspaces
            .read()
            .map_err(|_| missing())?
            .get(&self.locator)
            .cloned()
            .ok_or_else(missing)
    }
    async fn lock(&self, name: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.site.locks.lock().unwrap_or_else(|p| p.into_inner());
            locks.retain(|_, v| v.strong_count() > 0);
            if let Some(v) = locks.get(name).and_then(Weak::upgrade) {
                v
            } else {
                let v = Arc::new(AsyncMutex::new(()));
                locks.insert(name.into(), Arc::downgrade(&v));
                v
            }
        };
        lock.lock_owned().await
    }
    async fn principal(&self, workspace: &Workspace, owner: &str, task_id: &str) -> Result<String> {
        if !task_id.is_empty() {
            if workspace.account.is_some() {
                return Err(missing());
            }
            // 团队素材仅能由仍有有效预留和写权限的任务取用。
            let ok =
                beeftv_db::repo_team_ledger::jobs::execution(workspace.db.pool(), owner, task_id)
                    .await
                    .map_err(|_| missing())?
                    .is_some();
            let running = repo::get_task(workspace.db.pool(), owner, task_id)
                .await
                .map_err(db_error)?
                .is_some_and(|t| t.status == "running" && t.task_type.starts_with("team_"));
            return if ok && running {
                Ok(format!("team:{owner}"))
            } else {
                Err(missing())
            };
        }
        let id = match &workspace.account {
            Some(id) => id.clone(),
            None => repo::first_team_user_id(self.site.primary.pool())
                .await
                .map_err(db_error)?
                .ok_or_else(missing)?,
        };
        if !repo::get_team_user(self.site.primary.pool(), &id)
            .await
            .map_err(db_error)?
            .is_some_and(|u| u.active)
            || repo::ensure_default_workspace(workspace.db.pool())
                .await
                .map_err(db_error)?
                .id
                != owner
        {
            return Err(missing());
        }
        Ok(id)
    }

    async fn session(&self, owner: &str, task_id: &str, config: Settings) -> Result<Session> {
        let workspace = self.workspace()?;
        let actor = self.principal(&workspace, owner, task_id).await?;
        let endpoint = settings::endpoint(&config)?;
        let scope = sha256_hex(
            &json!([
                "ark-private-asset-v1",
                self.locator,
                owner,
                actor,
                endpoint.identity(),
                config.region,
                config.project_name,
                config.access_key_id
            ])
            .to_string(),
        );
        Ok(Session {
            owner: owner.into(),
            actor,
            task_id: task_id.into(),
            workspace,
            config,
            endpoint,
            scope,
        })
    }

    async fn current(&self, session: &Session) -> Result<()> {
        let actor = self
            .principal(&session.workspace, &session.owner, &session.task_id)
            .await?;
        if actor != session.actor {
            return Err(stale());
        }
        let now = self.load().await?;
        if !now.enabled
            || now.access_key_id != session.config.access_key_id
            || now.access_key_secret != session.config.access_key_secret
            || now.region != session.config.region
            || now.project_name != session.config.project_name
        {
            return Err(stale());
        }
        Ok(())
    }

    pub async fn sync_resource(
        &self,
        owner: &str,
        account: &str,
        resource_id: &str,
    ) -> Result<Value> {
        let s = self.session(owner, "", self.load().await?).await?;
        if s.actor != account {
            return Err(missing());
        }
        let media = source::resource(&s, resource_id).await?;
        self.ensure(&s, &media).await?;
        Ok(json!({"resourceId":media.id,"status":"active"}))
    }
}
