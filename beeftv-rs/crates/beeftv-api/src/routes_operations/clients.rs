//! 托管凭据只在站点主库验证。随后由网关选中原账号工作区，再按匹配的真实路由授权。
use super::*;
use crate::{access::Account, assistant_access, routes_features::Site};
use auth::{bad_client, header};
use axum::{
    extract::{FromRequestParts, MatchedPath, Request},
    http::{HeaderMap, header, request::Parts},
    middleware::Next,
    response::Response,
    routing::delete,
};
use beeftv_db::{Database, repo_operations::clients as store};

#[derive(Clone)]
struct Grant {
    workspace: String,
    actor: Actor,
    account: String,
}

pub(crate) async fn hosted_actor(root: &AppState, req: &mut Request) -> Result<Account, AppError> {
    let denied = || bad_client().0;
    let h = req.headers();
    if h.contains_key(header::COOKIE)
        || h.contains_key(header::ORIGIN)
        || h.contains_key("sec-fetch-site")
    {
        return Err(denied());
    }
    let (id, bearer) = auth::credentials(h).map_err(|e| e.0)?;
    let pool = root.db.pool();
    let row = store::hosted_client(pool, id, &sha256_hex(bearer))
        .await
        .map_err(AppError::internal)?
        .ok_or_else(denied)?;
    if row.user_id.is_empty() || !matches!(row.approval_mode.as_str(), "caller" | "ask") {
        return Err(denied());
    }
    let user = repo::get_team_user(pool, &row.site_account_id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(denied)?;
    let mut account = Account::load(&root.db, &user).await?;
    if !account.permits("agents") {
        return Err(denied());
    }
    // 外部凭据不能继承管理员或站点配置权限。
    account.is_admin = false;
    account.permissions.clear();
    let actor =
        auth::external_actor(id, &row.label, &row.mode, &row.approval_mode).map_err(|e| e.0)?;
    req.extensions_mut().insert(Grant {
        workspace: row.user_id,
        actor,
        account: row.site_account_id,
    });
    Ok(account)
}

pub(crate) async fn guard(State(s): State<AppState>, req: Request, next: Next) -> Result<Response> {
    if !req.headers().contains_key("x-beeftv-client") {
        return Ok(next.run(req).await);
    }
    let (mut parts, body) = req.into_parts();
    let path = parts
        .extensions
        .get::<MatchedPath>()
        .ok_or_else(bad_client)?
        .as_str();
    let path = path
        .strip_prefix("/api")
        .filter(|v| v.starts_with('/'))
        .unwrap_or(path)
        .to_owned();
    if !s.security.require_auth && path.starts_with("/assistant/") {
        // 原有本机宿主接口仍须经过独立的回环和会话守卫。
        return Ok(next.run(Request::from_parts(parts, body)).await);
    }
    let (actor, account) = if s.security.require_auth {
        let grant = parts.extensions.remove::<Grant>().ok_or_else(bad_client)?;
        if grant.workspace != s.workspace_id {
            return Err(bad_client());
        }
        (grant.actor, grant.account)
    } else {
        (
            Actor::from_request_parts(&mut parts, &s).await?,
            String::new(),
        )
    };
    let method = parts.method.as_str();
    if !matches!(
        (method, path.as_str()),
        (
            "GET",
            "/ops" | "/ops/orders" | "/ops/external-writes" | "/business/tools"
        ) | ("POST", "/ops/{op}" | "/ops/external-writes/{id}/undo")
    ) && let Some(write) = business::authorize(&actor, method, &path, &parts.headers)?
    {
        parts.extensions.insert(write);
    }
    let site = parts.extensions.get::<Site>().ok_or_else(bad_client)?;
    if !store::used(site.0.pool(), &s.workspace_id, &account, &actor.id).await?
        && !account.is_empty()
    {
        return Err(bad_client());
    }
    parts.headers.remove(header::AUTHORIZATION);
    parts.extensions.insert(actor);
    Ok(next.run(Request::from_parts(parts, body)).await)
}

pub(super) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/agent-clients", get(list).post(register))
        .route("/agent-clients/{id}", delete(revoke))
        .route("/business/tools", get(business::discover))
}

struct Manager {
    db: Database,
    account: String,
}

impl FromRequestParts<AppState> for Manager {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self> {
        let h = &parts.headers;
        let local = !s.security.require_auth;
        if !assistant_access::same_origin(h, local)
            || local && !auth::local(parts)
            || ["x-beeftv-assistant-turn", "x-beeftv-turn-id"]
                .iter()
                .any(|k| h.contains_key(*k))
        {
            return Err(bad_client());
        }
        if h.contains_key("x-beeftv-owner") {
            if !local || h.contains_key("x-beeftv-ui-session") || !auth::owner_matches(s, h) {
                return Err(bad_client());
            }
        } else {
            assistant_access::require_ui(s, h)?;
        }
        let account = if local {
            String::new()
        } else {
            parts
                .extensions
                .get::<Account>()
                .filter(|a| a.permits("agents"))
                .ok_or_else(bad_client)?
                .id
                .clone()
        };
        Ok(Self {
            db: parts
                .extensions
                .get::<Site>()
                .ok_or_else(bad_client)?
                .0
                .clone(),
            account,
        })
    }
}

async fn list(State(s): State<AppState>, m: Manager) -> ApiResult<Value> {
    let clients = if m.account.is_empty() {
        auth::registrations(&s, None).await?
    } else {
        store::clients(m.db.pool(), &s.workspace_id, &m.account, None).await?
    };
    Ok(ok(
        json!({"clients":clients,"cli":{"path":"beeftv-mcp","available":true,"installCommand":"","requiresLocalInstall":true}}),
    ))
}

fn api_base(h: &HeaderMap) -> Result<String> {
    let invalid = || AppError::bad_request("请从本站 HTTPS 或本机回环页面添加客户端");
    if h.get_all("host").iter().count() != 1 || h.get_all("origin").iter().count() > 1 {
        return Err(invalid().into());
    }
    let host = header(h, "host");
    let origin = header(h, "origin");
    let origin = if origin.is_empty() {
        let authority = host
            .parse::<axum::http::uri::Authority>()
            .map_err(|_| invalid())?;
        let scheme = if matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]") {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{host}")
    } else {
        origin.to_owned()
    };
    let url = url::Url::parse(&origin).map_err(|_| invalid())?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.origin().ascii_serialization() != origin
        || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
    {
        return Err(invalid().into());
    }
    Ok(format!("{origin}/api"))
}

async fn register(
    State(s): State<AppState>,
    m: Manager,
    h: HeaderMap,
    Json(input): Json<Value>,
) -> ApiResult<Value> {
    let base = api_base(&h)?;
    let (client, token) = auth::new_client(input, true)?;
    let config = json!({"mcpServers":{"beefTV":{"command":"beeftv-mcp","args":["--api-base",base,"--client-id",client["id"]],
        "env":{"BEEFTV_CLIENT_TOKEN":token}}}});
    let setup =
        json!({"kind":client["kind"],"title":"手动配置 BeefTV MCP","json":config.to_string()});
    store::add_client(
        m.db.pool(),
        &s.workspace_id,
        &m.account,
        &client,
        &sha256_hex(&token),
    )
    .await?;
    Ok(ok(json!({"client":client,"token":token,"setup":setup})))
}

async fn revoke(State(s): State<AppState>, m: Manager, Path(id): Path<String>) -> ApiResult<Value> {
    let legacy = m.account.is_empty() && !auth::registrations(&s, Some(&id)).await?.is_empty();
    store::revoke(m.db.pool(), &s.workspace_id, &m.account, &id, legacy).await?;
    Ok(ok(json!({"revoked":true})))
}
