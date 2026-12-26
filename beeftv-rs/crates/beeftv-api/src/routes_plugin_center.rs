//! 插件包以系统库为准，同一份运行时快照供插件中心、协议执行及技能分发使用。
mod archive;
mod install;
mod market;
mod record;
mod restore;
mod snapshot;

use crate::{ApiError, ApiResult, AppState, access::Account, ok};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::{Database, DbError, repo, repo_plugins};
use beeftv_providers::plugin_runtime::PluginRegistry;
use record::*;
use serde::Deserialize;
use serde_json::{Value, json};
use snapshot::Index;
use std::{
    collections::BTreeMap,
    path::{Path as FsPath, PathBuf},
};

type Result<T> = std::result::Result<T, AppError>;
type Identity = Option<Extension<Account>>;
fn err(status: u16, reason: &str, message: &str) -> AppError {
    AppError::new(status, message).with_reason(ErrorReason::Custom(reason.into()))
}
fn db_error(e: DbError) -> AppError {
    ApiError::from(e).0
}
fn missing() -> AppError {
    err(404, "plugin_not_found", "插件不存在")
}
fn reserved() -> AppError {
    err(
        409,
        "plugin_id_reserved",
        "内置插件不可通过安装包覆盖或移除",
    )
}

struct Actor {
    id: String,
    admin: bool,
}
impl Actor {
    fn read(s: &AppState, account: Identity) -> Result<Self> {
        match account {
            Some(Extension(a)) if !a.id.is_empty() => Ok(Self {
                id: a.id,
                admin: a.is_admin,
            }),
            None if !s.security.require_auth && !s.workspace_id.is_empty() => Ok(Self {
                id: s.workspace_id.clone(),
                admin: true,
            }),
            _ => Err(AppError::unauthorized("请先登录")),
        }
    }
    fn admin(s: &AppState, account: Identity) -> Result<Self> {
        let actor = Self::read(s, account)?;
        if !actor.admin {
            return Err(AppError::forbidden("仅管理员可管理系统插件"));
        }
        Ok(actor)
    }
}

pub async fn bootstrap(
    db: &Database,
    registry: &PluginRegistry,
    bundled_dir: &FsPath,
) -> Result<()> {
    let _guard = registry.lock_changes().await;
    if registry.bundled_dir().is_some() {
        return Ok(());
    }
    let mut index = Index::load(db).await?;
    index.initialize(db, registry, bundled_dir).await?;
    index
        .publish(db, registry, bundled_dir.to_owned(), "system")
        .await
}

fn bundled(s: &AppState) -> PathBuf {
    s.plugin_registry.bundled_dir().unwrap_or_default()
}

async fn ready(s: &AppState) -> Result<()> {
    if s.plugin_registry.bundled_dir().is_none() {
        bootstrap(&s.db, &s.plugin_registry, FsPath::new("")).await?;
    }
    Ok(())
}

pub(crate) async fn protocol_registry(
    s: &AppState,
    account: Identity,
    testing: bool,
) -> Result<PluginRegistry> {
    let actor = if testing {
        Actor::admin(s, account)?
    } else {
        Actor::read(s, account)?
    };
    ready(s).await?;
    Ok(s.plugin_registry.for_user(&actor.id))
}

struct Data {
    actor: Actor,
    index: Index,
    personal: repo_plugins::Personal,
}
impl Data {
    async fn read(s: &AppState, account: Identity) -> Result<Self> {
        let actor = Actor::read(s, account)?;
        ready(s).await?;
        let index = Index::load(&s.db).await?;
        let personal = repo_plugins::personal(s.db.pool(), &actor.id)
            .await
            .map_err(db_error)?;
        Ok(Self {
            actor,
            index,
            personal,
        })
    }
    fn user(&self) -> UserView<'_> {
        UserView {
            platform: &self.index.platform,
            personal: &self.personal,
        }
    }
    fn states(&self) -> BTreeMap<String, Value> {
        let user = self.user();
        let mut states: BTreeMap<_, _> = self
            .index
            .records
            .iter()
            .map(|(id, r)| (id.clone(), user.state(id, Some(r))))
            .collect();
        for id in APPLICATIONS {
            states
                .entry(id.to_string())
                .or_insert_with(|| user.state(id, None));
        }
        states
    }
}

async fn list(
    State(s): State<AppState>,
    account: Identity,
    show_system: Option<Extension<crate::routes_features::ListSystemPlugins>>,
) -> ApiResult<Value> {
    let data = Data::read(&s, account).await?;
    let user = data.user();
    let plugins: Vec<_> = data
        .index
        .records
        .values()
        .filter_map(|r| {
            if r.visible(&data.actor) {
                return Some(user.view(r));
            }
            // 显式允许显示的系统项只供浏览。不要下发协议请求模板、配置、入口和文件信息。
            if show_system.is_none() || !(r.trusted() || r.source == "uploaded") {
                return None;
            }
            let label = |s: &str| s.len() <= 160 && !s.is_empty() && safe_error(s) == s;
            let name = if label(r.name()) { r.name() } else { &r.id };
            let version = if label(r.version()) { r.version() } else { "" };
            let providers: Vec<_> = r
                .providers()
                .iter()
                .filter_map(|p| {
                    let id = strval(&p["id"]);
                    let capabilities: Vec<_> = items(&p["capabilities"])
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|v| matches!(*v, "image" | "video" | "audio" | "text"))
                        .collect();
                    valid_id(id).then(|| json!({"id":id,"label":id,"capabilities":capabilities}))
                })
                .collect();
            let view = user.view(r);
            Some(json!({
                "manifest":{"apiVersion":"beeftv.plugin/v2","id":r.id,"name":name,
                    "version":version,"description":"","permissions":[],"trusted":false,
                    "contributes":{"providers":providers}},
                "source":r.source,"management":view["management"],"status":view["status"],
                "fileName":"","package":"","sha256":"","installedAt":"","updatedAt":""
            }))
        })
        .collect();
    Ok(ok(json!({"plugins":plugins,"states":data.states()})))
}
async fn status(State(s): State<AppState>, account: Identity) -> ApiResult<Value> {
    let data = Data::read(&s, account).await?;
    Ok(ok(json!({"states":data.states()})))
}

#[derive(Deserialize)]
struct CatalogQuery {
    scope: Option<String>,
    capability: Option<String>,
}
fn operation(v: &Value) -> String {
    if !v.is_object() {
        return String::new();
    }
    let path = strval(&v["path"])
        .replace("{{model}}", "{model}")
        .replace("{{taskId}}", "{task_id}");
    format!("{} {path}", strval(&v["method"]).to_ascii_uppercase())
}

async fn catalog(
    State(s): State<AppState>,
    account: Identity,
    Query(q): Query<CatalogQuery>,
) -> ApiResult<Value> {
    let data = Data::read(&s, account).await?;
    let scope = q.scope.as_deref().unwrap_or("user.custom-channel").trim();
    let cap = q.capability.as_deref().unwrap_or_default().trim();
    let mut providers = vec![];
    let registry = s.plugin_registry.for_user(&data.actor.id);
    for r in data.index.records.values() {
        if !data.user().available(r) || !r.load_error.is_empty() {
            continue;
        }
        for p in r.providers() {
            if !items(&p["scopes"]).iter().any(|v| v == scope)
                || (!cap.is_empty() && !items(&p["capabilities"]).iter().any(|v| v == cap))
            {
                continue;
            }
            let workflows: Vec<_> = items(&r.manifest["contributes"]["workflows"])
                .iter()
                .filter(|w| {
                    w["providerId"] == p["id"]
                        && !strval(&w["capability"]).is_empty()
                        && items(&p["capabilities"]).contains(&w["capability"])
                        && (cap.is_empty() || w["capability"] == cap)
                })
                .collect();
            let module = !strval(&p["module"]).is_empty();
            let reason = registry.blocked_reason(strval(&p["id"]));
            let mut item = json!({
                "id":p["id"],"name":p["label"],"version":r.version(),"vendor":strval(&r.manifest["author"]),
                "categories":p["capabilities"],"scopes":p["scopes"],"enabled":reason.is_none(),
                "baseUrl":strval(&p["baseUrl"]),"authType":strval(&p["auth"]["type"]),
                "module":module,"aliases":items(&p["legacyAliases"]),"presets":items(&p["presets"]),
                "workflows":workflows,"retired":r.retired,"create":operation(&p["create"]),
                "poll":operation(&p["poll"]),"contentType":strval(&p["create"]["contentType"])
            });
            if let Some(reason) = reason {
                item["unavailableReason"] = json!(reason);
            }
            providers.push(item);
        }
    }
    Ok(ok(json!({"providers":providers})))
}

async fn packages(State(s): State<AppState>, account: Identity) -> ApiResult<Value> {
    let data = Data::read(&s, account).await?;
    let packages: Vec<_> = data
        .index
        .records
        .values()
        .filter(|r| {
            !r.package_dir.is_empty()
                && data.user().state(&r.id, Some(r))["effectiveEnabled"] == true
        })
        .map(|r| {
            let entry = format!("/api/plugins/{}/files", r.id);
            let skills: Vec<_> = r
                .skill_dirs
                .iter()
                .filter_map(|dir| dir.strip_prefix(&r.package_dir).ok())
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .collect();
            json!({"id":r.id,"name":r.name(),"version":r.version(),"packageDir":entry,
              "client":strval(&r.manifest["client"]),"skillDirs":skills})
        })
        .collect();
    Ok(ok(json!({"packages":packages})))
}

async fn package(
    State(s): State<AppState>,
    account: Identity,
    Path(id): Path<String>,
) -> std::result::Result<Response, ApiError> {
    let data = Data::read(&s, account).await?;
    let r = data.index.get(&id)?;
    if !r.visible(&data.actor) {
        return Err(AppError::forbidden("无权下载该插件包").into());
    }
    let blob = snapshot::blob(s.db.data_dir(), r)?;
    let extension = archive::extension(&blob);
    let mime = if extension == "tgz" {
        "application/gzip"
    } else {
        "application/zip"
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{id}.{extension}\""),
            ),
        ],
        blob,
    )
        .into_response())
}

fn mime(path: &str) -> Result<&'static str> {
    Ok(
        match path
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .as_deref()
        {
            Some("js" | "mjs") => "application/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("json" | "map") => "application/json; charset=utf-8",
            Some("md") => "text/markdown; charset=utf-8",
            Some("svg") => "image/svg+xml",
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("woff") => "font/woff",
            Some("woff2") => "font/woff2",
            _ => {
                return Err(err(
                    400,
                    "plugin_file_type_unsupported",
                    "不支持的插件资源类型",
                ));
            }
        },
    )
}

async fn file(
    State(s): State<AppState>,
    account: Identity,
    Path((id, path)): Path<(String, String)>,
) -> std::result::Result<Response, ApiError> {
    let data = Data::read(&s, account).await?;
    let r = data.index.get(&id)?;
    // 版本目录使同一页面更新时，ES 模块相对导入的 JS、样式等也切换到新包。
    let relative = if let Some(scoped) = path.strip_prefix("_v/") {
        let (version, rest) = scoped.split_once('/').ok_or_else(missing)?;
        let (revision, attempt) = version.split_once('.').ok_or_else(missing)?;
        if revision != r.package_sha256 || attempt.parse::<u32>().is_err() {
            return Err(err(
                409,
                "plugin_revision_conflict",
                "插件版本已变更，请刷新后重试",
            )
            .into());
        }
        rest
    } else {
        &path
    };
    let name = archive::relative(relative)
        .map_err(|_| err(400, "plugin_file_path_invalid", "插件文件路径不合法"))?;
    if !r.visible(&data.actor)
        || r.retired
        || data.user().state(&id, Some(r))["effectiveEnabled"] != true
    {
        return Err(AppError::forbidden("当前账号未启用该插件").into());
    }
    let content_type = mime(name)?;
    let dir = restore::package_dir(s.db.data_dir(), &bundled(&s), r)
        .map_err(|_| err(404, "plugin_file_not_found", "插件未提供资源目录"))?;
    let bytes = archive::read(&dir, name, 16 << 20)
        .map_err(|_| err(404, "plugin_file_not_found", "插件资源不存在"))?;
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct Activation {
    enabled: bool,
}
async fn activation(
    State(s): State<AppState>,
    account: Identity,
    Path(id): Path<String>,
    Json(q): Json<Activation>,
) -> ApiResult<Value> {
    ready(&s).await?;
    let _guard = s.plugin_registry.lock_changes().await;
    let mut data = Data::read(&s, account).await?;
    let state = data.states().remove(&id).ok_or_else(missing)?;
    if state["canToggle"] != true {
        return Err(AppError::forbidden("系统插件由管理员管理或已停用").into());
    }
    repo_plugins::set_personal(s.db.pool(), &data.actor.id, &id, q.enabled).await?;
    s.plugin_registry
        .set_blocked(&data.actor.id, &id, !q.enabled);
    data.personal.enabled.insert(id.clone(), q.enabled);
    data.personal.errors.remove(&id);
    Ok(ok(
        json!({"state":data.user().state(&id,data.index.records.get(&id))}),
    ))
}

async fn toggle(s: AppState, account: Identity, id: String, on: bool) -> ApiResult<Value> {
    let actor = Actor::admin(&s, account)?;
    ready(&s).await?;
    let _guard = s.plugin_registry.lock_changes().await;
    let mut index = Index::load(&s.db).await?;
    if let Some(r) = index.records.get_mut(&id) {
        if on {
            restore::reconcile(s.db.data_dir(), &bundled(&s), r, false)?;
            if let Some(package) = r.skill_package() {
                crate::routes_skills::validate_plugin(package).await?;
            }
        }
    } else if !APPLICATIONS.contains(&id.as_str()) {
        return Err(missing().into());
    }
    if let Some(r) = index.records.get_mut(&id) {
        r.set_enabled(on);
    }
    index.set_platform(&id, on);
    index.reset = Some(id.clone());
    index
        .publish(&s.db, &s.plugin_registry, bundled(&s), &actor.id)
        .await?;
    crate::routes_skills::sync_plugins(&s).await?;
    let personal = repo_plugins::personal(s.db.pool(), &actor.id).await?;
    let view = UserView {
        platform: &index.platform,
        personal: &personal,
    };
    Ok(ok(json!({"state":view.state(&id,index.records.get(&id))})))
}
async fn enable(
    State(s): State<AppState>,
    a: Identity,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    toggle(s, a, id, true).await
}
async fn disable(
    State(s): State<AppState>,
    a: Identity,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    toggle(s, a, id, false).await
}

#[derive(Deserialize)]
struct Report {
    error: String,
    revision: Option<String>,
}
async fn report(
    State(s): State<AppState>,
    account: Identity,
    Path(id): Path<String>,
    Json(q): Json<Report>,
) -> ApiResult<Value> {
    ready(&s).await?;
    let _guard = s.plugin_registry.lock_changes().await;
    let identified = account.as_ref().is_some_and(|a| {
        let lower = q.error.to_lowercase();
        [&a.id, &a.login, &a.display_name]
            .iter()
            .any(|name| !name.is_empty() && lower.contains(&name.to_lowercase()))
    });
    let mut data = Data::read(&s, account).await?;
    let r = data.index.get(&id)?;
    if !r.visible(&data.actor) {
        return Err(missing().into());
    }
    if let Some(rev) = &q.revision
        && rev != &r.package_sha256
    {
        return Err(err(
            409,
            "plugin_revision_conflict",
            "插件版本已变化，已忽略旧版本加载报告",
        )
        .into());
    }
    let message = if identified {
        "插件加载失败，已隐藏敏感信息".to_owned()
    } else {
        safe_error(&q.error)
    };
    if data.actor.admin && (!s.security.require_auth || strval(&r.manifest["client"]).is_empty()) {
        let r = data.index.records.get_mut(&id).ok_or_else(missing)?;
        if message.is_empty() {
            restore::reconcile(s.db.data_dir(), &bundled(&s), r, false)?;
        }
        r.load_error = message;
        r.updated_at = chrono::Utc::now().to_rfc3339();
        data.index.reset = Some(id.clone());
        data.index
            .publish(&s.db, &s.plugin_registry, bundled(&s), &data.actor.id)
            .await?;
        crate::routes_skills::sync_plugins(&s).await?;
        let r = data.index.get(&id)?;
        return Ok(ok(
            json!({"plugin":r.view(&r.load_error,data.user().available(r))}),
        ));
    }
    if strval(&r.manifest["client"]).is_empty() {
        return Err(AppError::forbidden("仅可上报网页插件加载错误").into());
    }
    repo_plugins::report(
        s.db.pool(),
        &data.actor.id,
        &id,
        &r.package_sha256,
        &message,
    )
    .await?;
    s.plugin_registry.set_blocked(
        &data.actor.id,
        &id,
        !message.is_empty() || (r.user_scoped() && data.personal.enabled.get(&id) == Some(&false)),
    );
    Ok(ok(
        json!({"plugin":r.view(&message,data.user().available(r))}),
    ))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route(
            "/plugins",
            get(list)
                .post(install::upload)
                .layer(axum::extract::DefaultBodyLimit::max(archive::MAX_UPLOAD)),
        )
        .route("/plugins/install", post(install::fetch))
        .route("/plugins/{id}/update", post(install::update))
        .route("/plugins/{id}", axum::routing::delete(install::uninstall))
        .route("/plugins/updates", get(market::updates))
        .route("/plugins/market/curated", get(market::curated))
        .route("/plugins/market/search", get(market::search))
        .route("/plugins/market/readme", get(market::readme))
        .route("/plugins/status", get(status))
        .route("/plugins/catalog", get(catalog))
        .route("/plugins/packages/enabled", get(packages))
        .route("/plugins/{id}/package", get(package))
        .route("/plugins/{id}/files/{*path}", get(file))
        .route("/plugins/{id}/enable", post(enable))
        .route("/plugins/{id}/disable", post(disable))
        .route("/plugins/{id}/activation", put(activation))
        .route("/plugins/{id}/load-error", post(report))
}
