//! Native audio/video elements cannot send a member Bearer header. Only
//! requests for the exact file may exchange this cookie for read access.
use super::*;
use crate::{routes_team_collab::is_https_request, security};
use axum::{http::Method, response::IntoResponse};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(crate) const NAME: &str = "beeftv_media_read";
const LIFE: Duration = Duration::from_secs(600);
const CAPACITY: usize = 2048;
const PER_SESSION: usize = 64;

#[derive(Clone)]
struct Grant {
    issued: Instant,
    session: String,
    member: String,
    team: String,
    resource: String,
    version: String,
}

static GRANTS: LazyLock<Mutex<HashMap<String, Grant>>> = LazyLock::new(Mutex::default);

#[derive(Clone)]
pub(crate) struct Access {
    pub(super) team: String,
    pub(super) resource: String,
}

fn denied() -> AppError {
    AppError::unauthorized("播放授权已失效，请重新获取")
}
fn version(row: &ResourceRow) -> String {
    sha256_hex(&format!(
        "{}\0{}\0{}\0{}",
        row.object_key, row.etag, row.size, row.kind
    ))
}
fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn remember(token: &str, grant: Grant) {
    let mut grants = GRANTS.lock().unwrap();
    grants.retain(|_, g| {
        g.issued.elapsed() < LIFE && (g.session != grant.session || g.resource != grant.resource)
    });
    let local = grants
        .values()
        .filter(|g| g.session == grant.session)
        .count()
        >= PER_SESSION;
    if (local || grants.len() >= CAPACITY)
        && let Some(key) = grants
            .iter()
            .filter(|(_, g)| !local || g.session == grant.session)
            .min_by_key(|(_, g)| g.issued)
            .map(|(k, _)| k.clone())
    {
        grants.remove(&key);
    }
    grants.insert(sha256_hex(token), grant);
}

fn explicit(headers: &HeaderMap) -> Result<Option<&str>, AppError> {
    if headers.contains_key(header::AUTHORIZATION) {
        let mut all = headers.get_all(header::AUTHORIZATION).iter();
        let token = all
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(denied)?;
        if all.next().is_some() {
            return Err(denied());
        }
        return Ok(Some(token));
    }
    if headers.contains_key(security::SESSION_HEADER_NAME) {
        if headers
            .get_all(security::SESSION_HEADER_NAME)
            .iter()
            .count()
            != 1
        {
            return Err(denied());
        }
        return security::explicit_session(headers, false)
            .map(Some)
            .ok_or_else(denied);
    }
    Ok(None)
}

pub(super) async fn issue(
    State(s): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let secret = explicit(&headers)?.ok_or_else(denied)?;
    if !valid_id(&id) || headers.contains_key("x-beeftv-client") {
        return Err(denied().into());
    }
    let session = sha256_hex(secret);
    let member = repo::resolve_member_session(s.db.pool(), &s.workspace_id, &session)
        .await?
        .ok_or_else(denied)?;
    let team = team_scope(&s, &headers, false).await?;
    let row = owned_resource(&team, &id).await?;
    if !matches!(row.kind.as_str(), "video" | "audio") || row.status != "ready" {
        return Err(AppError::bad_request("仅支持为已就绪的音视频申请播放授权").into());
    }
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let secure = if is_https_request(&headers) {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "{NAME}={token}; HttpOnly; SameSite=Strict; Max-Age={}; Path=/api/team/resources/{id}/file{secure}",
        LIFE.as_secs()
    );
    remember(
        &token,
        Grant {
            issued: Instant::now(),
            session,
            member: member.id,
            team: team.workspace_id,
            resource: id,
            version: version(&row),
        },
    );
    Ok((
        [
            (header::SET_COOKIE, cookie),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        ok(json!({"expiresIn":LIFE.as_secs()})),
    )
        .into_response())
}

pub(crate) async fn authorize(
    s: &AppState,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Result<Option<Access>, AppError> {
    let Some(id) = path
        .strip_prefix("/team/resources/")
        .and_then(|s| s.strip_suffix("/file"))
    else {
        return Ok(None);
    };
    if !matches!(*method, Method::GET | Method::HEAD)
        || !valid_id(id)
        || explicit(headers)?.is_some()
    {
        return Ok(None);
    }
    let mut found = None;
    for raw in headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
    {
        for (name, value) in raw.split(';').filter_map(|s| s.trim().split_once('=')) {
            if name == NAME && found.replace(value).is_some() {
                return Err(denied());
            }
        }
    }
    let Some(token) = found else { return Ok(None) };
    let grant = GRANTS
        .lock()
        .unwrap()
        .get(&sha256_hex(token))
        .cloned()
        .filter(|g| g.resource == id && g.issued.elapsed() < LIFE)
        .ok_or_else(denied)?;
    let member = repo::resolve_member_session(s.db.pool(), &s.workspace_id, &grant.session)
        .await
        .map_err(AppError::internal)?
        .filter(|m| {
            m.id == grant.member
                && m.team_id == grant.team
                && matches!(
                    m.role.as_str(),
                    "owner" | "admin" | "editor" | "member" | "viewer"
                )
        })
        .ok_or_else(denied)?;
    let row = repo::get_resource(s.db.pool(), &member.team_id, id)
        .await
        .map_err(AppError::internal)?
        .filter(|r| r.status == "ready" && version(r) == grant.version)
        .ok_or_else(denied)?;
    Ok(Some(Access {
        team: member.team_id,
        resource: row.id,
    }))
}
