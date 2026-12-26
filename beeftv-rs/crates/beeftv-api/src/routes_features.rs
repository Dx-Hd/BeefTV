//! 站点开关取自主库，转写可用性来自正在使用的个人工作区，不共用其他账号的连接。
use crate::{
    ApiError, ApiResult, AppState,
    access::{Account, SystemModels},
    ok,
};
use axum::{
    Extension,
    extract::{Request, State},
    middleware::Next,
    response::Response,
    routing::get,
};
use beeftv_core::AppError;
use beeftv_db::{Database, repo_features};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
mod appearance;
mod settings;

#[derive(Clone)]
pub(crate) struct Site(pub Database);

/// 仅允许插件中心列表展示额外的系统插件摘要，不授权包下载、执行或管理。
#[derive(Clone, Copy)]
pub(crate) struct ListSystemPlugins;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Flags {
    short_drama_enabled: bool,
    task_center_enabled: bool,
    custom_channels_enabled: bool,
    frontend_models_enabled: bool,
    plugin_center_enabled: bool,
    system_plugins_visible_to_users: Option<bool>,
    timeline_transcription_enabled: bool,
}
impl Default for Flags {
    fn default() -> Self {
        Self {
            short_drama_enabled: true,
            task_center_enabled: true,
            custom_channels_enabled: true,
            frontend_models_enabled: false,
            plugin_center_enabled: true,
            system_plugins_visible_to_users: None,
            timeline_transcription_enabled: true,
        }
    }
}

async fn flags(
    s: &AppState,
    site: Option<&Site>,
) -> Result<(Flags, Option<repo_features::Setting>), ApiError> {
    let source = if s.security.require_auth {
        &site
            .ok_or_else(|| AppError::new(503, "站点配置尚未就绪"))?
            .0
    } else {
        &s.db
    };
    let row = repo_features::setting(source.pool(), "feature_availability").await?;
    let mut switches = if let Some(row) = &row {
        // serde 的结构体默认也可按位置读取数组，存储合同仅接受带名称的字段。
        if !row.raw.trim_start().starts_with('{') {
            return Err(AppError::new(500, "功能开放配置格式无效").into());
        }
        serde_json::from_str::<Flags>(&row.raw).map_err(AppError::internal)?
    } else {
        Flags::default()
    };
    // 独立桌面工作区按原合同可见。托管账号需由站点显式开放额外的列表项。
    switches
        .system_plugins_visible_to_users
        .get_or_insert(!s.security.require_auth);
    Ok((switches, row))
}

pub(crate) struct Projection {
    pub features: Value,
    pub provider_calls: bool,
}
pub(crate) async fn availability(
    s: &AppState,
    site: Option<&Site>,
    actor: Option<&Account>,
) -> Result<Projection, ApiError> {
    if s.security.require_auth && actor.is_none() {
        return Err(AppError::unauthorized("请先登录账号").into());
    }
    let (mut gates, row) = flags(s, site).await?;
    // 这里只判定已配置且凭据有效的渠道，不发探测请求，不把缺少模型的帐号当成有转写能力。
    let dir = s.db.data_dir().to_owned();
    let (official, speech) =
        tokio::task::spawn_blocking(
            move || match crate::routes_connection::cached_catalog(&dir) {
                Ok(Some(catalog)) => (
                    catalog["models"].as_array().is_some_and(|v| !v.is_empty()),
                    !beeftv_domain::pricing::transcription_models(&catalog).is_empty(),
                ),
                _ => (false, false),
            },
        )
        .await
        .map_err(AppError::internal)?;
    let provider_calls = gates.custom_channels_enabled || official;
    gates.timeline_transcription_enabled &=
        speech || beeftv_tasks::worker::transcription::local_config().is_ok();
    gates.frontend_models_enabled &= official;
    let mut features = json!(gates);
    features["configured"] = json!(row.is_some());
    if let Some(row) = row {
        if !row.updated_at.is_empty() {
            features["updatedAt"] = json!(row.updated_at);
        }
        if !row.updated_by.is_empty()
            && (!s.security.require_auth || actor.is_some_and(|a| a.is_admin))
        {
            features["updatedBy"] = json!(row.updated_by);
        }
    }
    Ok(Projection {
        features,
        provider_calls,
    })
}

async fn get_features(
    State(s): State<AppState>,
    site: Option<Extension<Site>>,
    actor: Option<Extension<Account>>,
) -> ApiResult<Value> {
    let view = availability(&s, site.as_deref(), actor.as_deref()).await?;
    Ok(ok(json!({"features":view.features})))
}

// 已启用的包、协议元数据及运行状态由画布和模型编辑器共用。
fn plugin_runtime(path: &str) -> bool {
    matches!(
        path,
        "/plugins/catalog" | "/plugins/status" | "/plugins/packages/enabled"
    ) || matches!(
        path.split('/').collect::<Vec<_>>().as_slice(),
        ["", "plugins", _, "load-error"] | ["", "plugins", _, "files", _, ..]
    )
}

pub(crate) async fn guard(
    State(s): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let path = req.uri().path().trim_end_matches('/');
    let family = path.split('/').nth(1).unwrap_or_default();
    let management = req.extensions().get::<SystemModels>().is_some();
    let admin = !s.security.require_auth
        || req
            .extensions()
            .get::<Account>()
            .is_some_and(|a| a.is_admin);
    // 任务中心只控制入口。生成中的轮询、取消、团队操作和插件管理员纠错都须继续遵守原来的授权。
    let site = req.extensions().get::<Site>();
    let denied = match family {
        "projects" | "project-folders" | "style-profiles" => {
            (!flags(&s, site).await?.0.short_drama_enabled).then_some("短剧创作")
        }
        "ai" if !management && matches!(path, "/ai/models" | "/ai/custom" | "/ai/request-urls") => {
            (!flags(&s, site).await?.0.custom_channels_enabled).then_some("自定义渠道")
        }
        "plugins" if !management && !admin && !plugin_runtime(path) => {
            let gates = flags(&s, site).await?.0;
            if gates.system_plugins_visible_to_users == Some(true) && path == "/plugins" {
                req.extensions_mut().insert(ListSystemPlugins);
            }
            (!gates.plugin_center_enabled).then_some("插件中心")
        }
        "timeline" if path == "/timeline/transcriptions" => {
            (!flags(&s, site).await?.0.timeline_transcription_enabled).then_some("字幕转写")
        }
        _ => None,
    };
    if let Some(name) = denied {
        return Err(AppError::forbidden(format!("{name}暂未开放")).into());
    }
    Ok(next.run(req).await)
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/features", get(get_features))
        .route("/public/appearance", get(appearance::public))
        .route("/public/appearance/assets/{slot}", get(appearance::asset))
        .route(
            "/appearance",
            get(appearance::get_config).put(appearance::save),
        )
}
