//! 托管入口先核对身份和权限，再为该请求选择完整的业务运行时。
use crate::{ApiError, AppState, security};
use axum::{
    Router,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, Uri, header},
    response::{IntoResponse, Response},
};
use beeftv_agent::AgentRuntime;
use beeftv_core::{AppError, password};
use beeftv_db::{Database, DbConfig, models::TeamUserRow, repo, repo_team_admin};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_tasks::text_replay::TextReplayHub;
use std::{collections::HashMap, convert::Infallible, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;
use tower::ServiceExt;

#[derive(Clone)]
pub struct Account {
    pub id: String,
    pub login: String,
    pub display_name: String,
    pub is_admin: bool,
    pub owns_primary: bool,
    pub permissions: Vec<String>,
}

impl Account {
    pub async fn load(db: &Database, user: &TeamUserRow) -> Result<Self, AppError> {
        if !user.active || user.id.trim().is_empty() {
            return Err(AppError::unauthorized("账号已失效"));
        }
        let owns_primary = repo::is_first_team_user(db.pool(), &user.id)
            .await
            .map_err(AppError::internal)?;
        let is_admin = repo_team_admin::is_super_admin(db.pool(), &user.id)
            .await
            .map_err(AppError::internal)?;
        let permissions = if is_admin {
            ["channels", "storage", "points", "agents"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        } else {
            repo_team_admin::grants(db.pool(), &user.id)
                .await
                .map_err(AppError::internal)?
        };
        Ok(Self {
            id: user.id.clone(),
            login: user.login.clone(),
            display_name: user.display_name.clone(),
            is_admin,
            owns_primary,
            permissions,
        })
    }

    pub fn permits(&self, permission: &str) -> bool {
        self.is_admin || self.permissions.iter().any(|s| s == permission)
    }

    pub async fn from_headers(
        db: &Database,
        headers: &HeaderMap,
        bearer: bool,
    ) -> Result<Self, AppError> {
        let token = security::extract_session_token(headers, bearer)
            .ok_or_else(|| AppError::unauthorized("请先登录账号"))?;
        let user =
            repo::resolve_team_user_by_session_hash(db.pool(), &password::sha256_hex(&token))
                .await
                .map_err(AppError::internal)?
                .ok_or_else(|| AppError::unauthorized("登录会话无效或已过期"))?;
        Self::load(db, &user).await
    }

    fn require(&self, permission: &str) -> Result<(), AppError> {
        if self.permits(permission) {
            Ok(())
        } else {
            Err(AppError::forbidden("当前账号缺少此项管理权限"))
        }
    }

    pub(crate) fn require_team_management(&self) -> Result<(), AppError> {
        if !self.is_admin {
            return Err(AppError::forbidden("仅最高管理员可以管理团队和积分账本"));
        }
        Ok(())
    }

    pub(crate) fn bound_account(&self, h: &HeaderMap) -> Result<bool, AppError> {
        let mut bound = false;
        for name in ["x-dxtv-personal-account", "x-dxtv-account"] {
            for value in h.get_all(name) {
                if value.as_bytes() != self.id.as_bytes() {
                    return Err(AppError::conflict("账号已切换，请刷新页面"));
                }
                bound = true;
            }
        }
        Ok(bound)
    }

    fn check_binding(&self, req: &Request, team: bool) -> Result<(), AppError> {
        let h = req.headers();
        let explicit = security::explicit_session(h, site_bearer(req)).is_some();
        let mut bound = self.bound_account(h)?;
        if matches!(*req.method(), Method::GET | Method::HEAD)
            && (req.uri().path().starts_with("/resources/")
                || matches!(
                    req.uri().path().split('/').collect::<Vec<_>>().as_slice(),
                    ["", "skills", id, "file", "raw"] if !id.is_empty()
                ))
        {
            for (_, id) in
                url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
                    .filter(|(k, _)| k == "account")
            {
                if id != self.id {
                    return Err(AppError::conflict("资源所属账号已切换"));
                }
                bound = true;
            }
        }
        if !team && !bound && !explicit && !same_origin_plugin_read(req) {
            return Err(AppError::conflict("当前页面未绑定账号，请刷新后重试"));
        }
        Ok(())
    }
}

// 原生 ES 模块、样式和随包市场的 fetch 不能由 http 拦截器补账号头。
// 仅在站点会话已验证且浏览器声明同源时为这些只读资源放行。
fn same_origin_plugin_read(req: &Request) -> bool {
    if !matches!(*req.method(), Method::GET | Method::HEAD)
        || !req
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|v| v == "same-origin")
    {
        return false;
    }
    match req.uri().path().split('/').collect::<Vec<_>>().as_slice() {
        ["", "plugins", id, "files", file, ..] => !id.is_empty() && !file.is_empty(),
        ["", "plugins", "market", "curated" | "search" | "readme"] => true,
        _ => false,
    }
}

fn personal_plugin_action(method: &Method, path: &str) -> bool {
    matches!(
        (method, path.split('/').collect::<Vec<_>>().as_slice()),
        (&Method::PUT, ["", "plugins", _, "activation"])
            | (&Method::POST, ["", "plugins", _, "load-error"])
    )
}

#[derive(Clone, Copy)]
pub(crate) struct PricingView;

/// 系统模型不得随最高管理员身份切换到某人的私人工作区。
#[derive(Clone)]
pub(crate) struct SystemModels(pub PathBuf);

impl SystemModels {
    pub fn directory(state: &AppState) -> PathBuf {
        let dir = state.db.data_dir();
        if state.security.require_auth {
            // 与个人库并列，纳入既有的按目录加密备份。
            beeftv_core::connection::system_dir(dir)
        } else {
            dir.to_owned()
        }
    }
}

fn at(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Supplied or malformed account credentials must never silently select the
/// credential-free local workspace principal.
pub(crate) fn claims_account(h: &HeaderMap) -> bool {
    [
        "authorization",
        security::SESSION_HEADER_NAME,
        "x-dxtv-account",
        "x-dxtv-personal-account",
    ]
    .iter()
    .any(|key| h.contains_key(*key))
        || h.get_all(header::COOKIE).iter().any(|value| {
            value.to_str().map_or(true, |cookies| {
                cookies.split(';').any(|cookie| {
                    cookie
                        .split('=')
                        .next()
                        .is_some_and(|k| k.trim() == security::TEAM_SESSION_COOKIE)
                })
            })
        })
}

pub(crate) fn config_permission(path: &str) -> Option<&'static str> {
    match path {
        "/workspace/model-config"
        | "/workspace/model-config/capability"
        | "/ai/models"
        | "/ai/request-urls"
        | "/beeftv/connection"
        | "/beeftv/connection/start"
        | "/beeftv/connection/cancel"
        | "/beeftv/connection/disconnect"
        | "/beeftv/connection/models"
        | "/plugins"
        | "/plugins/status"
        | "/plugins/catalog" => Some("channels"),
        "/assistant/settings" => Some("agents"),
        "/media-upscale/capabilities" => Some("points"),
        _ if at(path, "/settings/providers") => Some("channels"),
        "/settings/ark-private-assets" => Some("storage"),
        _ if at(path, "/settings/reference-storage") => Some("storage"),
        "/settings/catalog-price-reference" | "/settings/transcription-models/refresh" => {
            Some("points")
        }
        _ if path
            .strip_prefix("/settings/")
            .and_then(beeftv_domain::pricing::Kind::for_path)
            .is_some() =>
        {
            Some("points")
        }
        _ => None,
    }
}

fn personal_dir(db: &Database, id: &str) -> PathBuf {
    db.data_dir()
        .join("personal-workspaces")
        .join(password::sha256_hex(id))
}

struct Inner {
    root: AppState,
    primary: Router,
    routes: Router<AppState>,
    personal: Mutex<HashMap<String, Router>>,
}

#[derive(Clone)]
pub(crate) struct WorkspaceGateway(Arc<Inner>);

fn workspace_router(routes: Router<AppState>, s: AppState) -> Router {
    let sync = crate::routes_skills::SkillSync::new(&s);
    let initial = sync.clone();
    let background = s.clone();
    crate::routes_skills::start_sync(&s);
    crate::routes_resources::cleanup::start(&s);
    tokio::spawn(async move {
        // 无效技能包不能锁死管理员卸载入口。下一次访问技能相关接口时会再核对。
        match initial.refresh().await {
            Ok(()) => crate::routes_assistant::resume(background),
            Err(err) => tracing::warn!(status = err.status, "插件技能未能同步，暂停助手自动恢复"),
        }
    });
    routes
        .layer(axum::middleware::from_fn_with_state(
            s.clone(),
            crate::correlation::upstream,
        ))
        .layer(axum::middleware::from_fn_with_state(
            s.clone(),
            crate::routes_user_data::canvas_body,
        ))
        .layer(axum::middleware::from_fn_with_state(
            sync,
            crate::routes_skills::refresh_plugins,
        ))
        .layer(axum::middleware::from_fn_with_state(
            s.clone(),
            crate::routes_features::guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            s.clone(),
            crate::assistant_access::guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            s.clone(),
            crate::routes_operations::guard,
        ))
        .with_state(s)
}

fn site_bearer(req: &Request) -> bool {
    let path = req.uri().path();
    path != "/ai/custom"
        && !((at(path, "/ops") || at(path, "/assistant"))
            && req.headers().contains_key("x-beeftv-client"))
}

impl WorkspaceGateway {
    pub fn new(root: AppState, routes: Router<AppState>) -> Self {
        if !root.security.require_auth {
            crate::workflow_executor::resume(root.clone());
        }
        let primary = workspace_router(routes.clone(), root.clone());
        let gateway = Self(Arc::new(Inner {
            root,
            primary,
            routes,
            personal: Mutex::new(HashMap::new()),
        }));
        if gateway.0.root.security.require_auth {
            let copy = gateway.clone();
            tokio::spawn(async move {
                if let Err(e) = copy.resume_workspaces().await {
                    tracing::error!(status = e.status, "个人任务恢复初始化失败");
                }
            });
        }
        gateway
    }

    // 服务重启后，已有个人任务不依赖用户重新打开网页才能恢复。
    async fn resume_workspaces(&self) -> Result<(), AppError> {
        let root = &self.0.root;
        // 首账号的个人任务保存在站点原库。管理员可转让，原库归属不随之变化。
        let Some(owner) = repo::first_team_user_id(root.db.pool())
            .await
            .map_err(AppError::internal)?
            .filter(|id| !id.trim().is_empty())
        else {
            return Ok(());
        };
        if repo::get_team_user(root.db.pool(), &owner)
            .await
            .map_err(AppError::internal)?
            .is_some_and(|user| user.active)
        {
            crate::workflow_executor::resume(root.clone());
        }
        if !root.db.data_dir().join("personal-workspaces").is_dir() {
            return Ok(());
        }
        for user in repo::list_all_team_users(root.db.pool())
            .await
            .map_err(AppError::internal)?
        {
            if user.active
                && user.id != owner
                && !user.id.trim().is_empty()
                && DbConfig::from_data_dir(personal_dir(&root.db, &user.id))
                    .db_path()
                    .is_file()
                && self.personal_router(&user.id).await.is_err()
            {
                tracing::error!("已有个人工作区初始化失败");
            }
        }
        Ok(())
    }

    async fn personal_router(&self, id: &str) -> Result<Router, AppError> {
        let mut apps = self.0.personal.lock().await;
        if let Some(app) = apps.get(id) {
            return Ok(app.clone());
        }
        let root = &self.0.root;
        let dir = personal_dir(&root.db, id);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(AppError::internal)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .await
                .map_err(AppError::internal)?;
        }
        let db = Database::open(&DbConfig::from_data_dir(&dir))
            .await
            .map_err(AppError::internal)?;
        db.ensure_core_tables().await.map_err(AppError::internal)?;
        beeftv_core::model_config::load(&dir)?;
        let workspace_id = repo::ensure_default_workspace(db.pool())
            .await
            .map_err(AppError::internal)?
            .id;
        let storage = LocalResourceStore::from_data_dir(&dir);
        let text_replay = TextReplayHub::new();
        let plugin_registry = root.plugin_registry.for_user(id);
        let worker = root.worker.spawn_peer_for_account(
            db.clone(),
            text_replay.clone(),
            storage.clone(),
            plugin_registry.clone(),
            id,
        );
        let agent = AgentRuntime::new(WorkspaceOps::new(
            db.clone(),
            workspace_id.clone(),
            Some(worker.clone()),
        ));
        let state = AppState {
            db,
            workspace_id,
            text_replay,
            storage,
            worker,
            agent,
            plugin_registry,
            ..root.clone()
        };
        crate::routes_skills::seed(&state).await?;
        crate::workflow_executor::resume(state.clone());
        let app = workspace_router(self.0.routes.clone(), state);
        apps.insert(id.to_string(), app.clone());
        Ok(app)
    }

    async fn select(&self, req: &mut Request) -> Result<Router, AppError> {
        let root = &self.0.root;
        req.extensions_mut()
            .insert(crate::routes_features::Site(root.db.clone()));
        let path = req.uri().path().to_owned();
        let path = path.as_str();
        let normalized = path
            .strip_prefix("/system-config")
            .filter(|p| p.starts_with('/'))
            .unwrap_or(path);
        security::check_rate(root, req, normalized)?;
        if root.security.require_auth && req.headers().contains_key("x-beeftv-client") {
            let account = crate::routes_operations::hosted_actor(root, req).await?;
            req.extensions_mut().insert(account.clone());
            return if account.owns_primary {
                root.plugin_registry.bind_primary_once(&account.id);
                Ok(self.0.primary.clone())
            } else {
                self.personal_router(&account.id).await
            };
        }
        if let Some(access) = crate::routes_team_media::playback_access::authorize(
            root,
            req.method(),
            path,
            req.headers(),
        )
        .await?
        {
            req.extensions_mut().insert(access);
            return Ok(self.0.primary.clone());
        }
        if !root.security.require_auth || security::is_public_api_path(req.method(), path) {
            let team_management = at(path, "/teams");
            let pricing = at(path, "/settings") && config_permission(path) == Some("points");
            if !root.security.require_auth
                && (team_management || pricing)
                && claims_account(req.headers())
            {
                let account = Account::from_headers(&root.db, req.headers(), true).await?;
                account.bound_account(req.headers())?;
                if team_management {
                    account.require_team_management()?;
                } else {
                    account.require("points")?;
                }
                req.extensions_mut().insert(account);
            }
            return Ok(self.0.primary.clone());
        }
        let team = at(path, "/team");
        if team && !at(path, "/team/account") && !at(path, "/team/teams") {
            let token = security::extract_session_token(req.headers(), true)
                .ok_or_else(|| AppError::unauthorized("请先进入团队"))?;
            repo::resolve_member_session(
                root.db.pool(),
                &root.workspace_id,
                &password::sha256_hex(&token),
            )
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::unauthorized("请重新进入团队"))?;
            return Ok(self.0.primary.clone());
        }
        // 中转请求的 Authorization 属于模型上游，不能代替本地账号。
        let account = Account::from_headers(&root.db, req.headers(), site_bearer(req)).await?;
        account.check_binding(req, team)?;
        if at(path, "/agent-clients") {
            account.require("agents")?;
        }
        if account.owns_primary {
            root.plugin_registry.bind_primary_once(&account.id);
        }
        req.extensions_mut().insert(account.clone());
        if at(path, "/teams") || at(path, "/team/account/point-admin") {
            account.require_team_management()?;
            return Ok(self.0.primary.clone());
        }
        if team {
            return Ok(self.0.primary.clone());
        }
        if path != normalized {
            let permission = config_permission(normalized)
                .ok_or_else(|| AppError::not_found("系统设置项不存在"))?;
            if !account.permits(permission)
                && account.permits("points")
                && req.method() == Method::GET
                && normalized == "/workspace/model-config"
            {
                req.extensions_mut().insert(PricingView);
            } else {
                account.require(permission)?;
            }
            req.extensions_mut()
                .insert(SystemModels(SystemModels::directory(root)));
            let tail = req
                .uri()
                .query()
                .map(|v| format!("?{v}"))
                .unwrap_or_default();
            *req.uri_mut() = format!("{normalized}{tail}")
                .parse::<Uri>()
                .map_err(|_| AppError::bad_request("设置路径无效"))?;
            return Ok(self.0.primary.clone());
        }
        if at(path, "/settings") && !at(path, "/settings/prompt-templates") {
            let permission =
                config_permission(path).ok_or_else(|| AppError::forbidden("未授权的系统设置"))?;
            account.require(permission)?;
            return Ok(self.0.primary.clone());
        }
        if path == "/points/estimate" {
            return Ok(self.0.primary.clone());
        }
        if at(path, "/plugins") {
            if account.is_admin
                || matches!(*req.method(), Method::GET | Method::HEAD)
                || personal_plugin_action(req.method(), path)
            {
                return Ok(self.0.primary.clone());
            }
            return Err(AppError::forbidden("仅系统管理员可更改已安装的插件"));
        }
        if path == "/appearance"
            || at(path, "/system")
            || at(path, "/diagnostics")
            || (path == "/assistant/host/restart" && !account.is_admin)
        {
            return if account.is_admin {
                Ok(self.0.primary.clone())
            } else {
                Err(AppError::forbidden("该操作仅对系统管理员开放"))
            };
        }
        // 最高管理员可以转移，原库的个人数据始终属于原账号。
        if account.owns_primary {
            return Ok(self.0.primary.clone());
        }
        self.personal_router(&account.id).await
    }

    pub async fn dispatch(&self, mut req: Request) -> Result<Response, Infallible> {
        let public_asset = security::public_appearance_asset(req.method(), req.uri().path());
        let mut response = match self.select(&mut req).await {
            Ok(router) => router.oneshot(req).await?,
            Err(err) => ApiError(err).into_response(),
        };
        if self.0.root.security.require_auth && !(public_asset && response.status().is_success()) {
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
        }
        Ok(response)
    }
}
