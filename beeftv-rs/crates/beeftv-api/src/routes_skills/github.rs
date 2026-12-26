use super::*;
use axum::extract::Request;
use beeftv_db::{Database, repo_skill_context::Error as SkillError};
use beeftv_providers::{client::SafeHttpClient, outbound::OutboundPolicy};
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, USER_AGENT};
use serde::Deserialize;
use std::time::Duration;
use url::Url;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    url: String,
    #[serde(default, rename = "ref")]
    reference: String,
    #[serde(default)]
    subdir: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    is_private: bool,
    #[serde(default)]
    auto_update: bool,
}

struct Repository {
    owner: String,
    name: String,
    reference: String,
    subdir: String,
}
fn bad() -> AppError {
    AppError::bad_request("请输入有效的公开 GitHub 仓库地址、分支和技能目录")
}
fn upstream() -> AppError {
    AppError::new(502, "GitHub 技能读取失败")
}
fn sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}
fn valid_ref(text: &str) -> bool {
    text.len() <= 255
        && package::valid_path(text)
        && !text.contains("..")
        && !text.contains([' ', '~', '^', '[', '#', '%'])
        && !text.contains("@{")
}
fn decode(segment: &str) -> Result<String, AppError> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut it = segment.bytes();
    while let Some(c) = it.next() {
        let mut nibble = || {
            it.next()
                .and_then(|n| char::from(n).to_digit(16))
                .map(|n| n as u8)
                .ok_or_else(bad)
        };
        bytes.push(if c == b'%' {
            nibble()? * 16 + nibble()?
        } else {
            c
        })
    }
    let value = String::from_utf8(bytes).map_err(|_| bad())?;
    if value.contains(['\\', '/']) {
        return Err(bad());
    }
    Ok(value)
}
impl Repository {
    fn parse(raw: &str, reference: &str, subdir: &str) -> Result<Self, AppError> {
        let raw = raw.trim();
        let url = Url::parse(raw).map_err(|_| bad())?;
        if raw.len() > 2048
            || raw.contains('\\')
            || raw.chars().any(char::is_control)
            || url.scheme() != "https"
            || url.host_str() != Some("github.com")
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(bad());
        }
        let parts = url
            .path()
            .trim_matches('/')
            .split('/')
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        if parts.len() < 2 || (parts.len() != 2 && (parts.len() < 4 || parts[2] != "tree")) {
            return Err(bad());
        }
        let owner = &parts[0];
        let name = parts[1].strip_suffix(".git").unwrap_or(&parts[1]);
        if [owner.as_str(), name].iter().any(|item| {
            item.is_empty()
                || item.len() > 100
                || matches!(*item, "." | "..")
                || !item
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        }) {
            return Err(bad());
        }
        let mut branch = reference.trim().to_owned();
        let mut folder = subdir.trim().trim_matches('/').to_owned();
        if parts.len() >= 4 {
            if branch.is_empty() {
                branch = parts[3].clone()
            }
            if folder.is_empty() && parts.len() > 4 {
                folder = parts[4..].join("/")
            }
        }
        if (!branch.is_empty() && !valid_ref(&branch))
            || (!folder.is_empty() && !package::valid_path(&folder))
        {
            return Err(bad());
        }
        Ok(Self {
            owner: owner.clone(),
            name: name.to_owned(),
            reference: branch,
            subdir: folder,
        })
    }
}

struct Github {
    client: SafeHttpClient,
    api: String,
    zip: String,
}
impl Github {
    fn configured() -> Result<Self, AppError> {
        let base = std::env::var("CANVAS_GITHUB_SKILL_TEST_SERVER").unwrap_or_default();
        let (api, zip, hosts) = if base.trim().is_empty() {
            (
                "https://api.github.com".into(),
                "https://codeload.github.com".into(),
                Vec::new(),
            )
        } else {
            // 仅进程启动配置可指定回环模拟器，前端传入的仓库地址绝不作为出站主机。
            let port = base
                .strip_prefix("http://127.0.0.1:")
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|port| *port != 0)
                .ok_or_else(|| AppError::new(503, "GitHub 模拟服务设置无效"))?;
            let server = format!("http://127.0.0.1:{port}");
            (server.clone(), server, vec!["127.0.0.1".into()])
        };
        let client = SafeHttpClient::new(OutboundPolicy {
            allow_private_upstreams: false,
            allowed_private_hosts: hosts,
        })
        .map_err(AppError::internal)?;
        Ok(Self { client, api, zip })
    }
    async fn bytes(&self, origin: &str, path: &[&str], limit: usize) -> Result<Vec<u8>, AppError> {
        let mut url = Url::parse(origin).map_err(|_| upstream())?;
        url.path_segments_mut()
            .map_err(|_| upstream())?
            .extend(path);
        let client = self.client.for_origin(origin).map_err(|_| upstream())?;
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("BeefTV-Skills"));
        if limit == 1 << 20 {
            headers.insert(
                ACCEPT,
                HeaderValue::from_static("application/vnd.github+json"),
            );
        }
        let mut response = client
            .send_json(Method::GET, url.as_str(), headers, None)
            .await
            .map_err(|_| upstream())?;
        if !response.status().is_success()
            || response.content_length().is_some_and(|n| n > limit as u64)
        {
            return Err(upstream());
        }
        let mut data = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(|_| upstream())? {
            if data.len() + bytes.len() > limit {
                return Err(upstream());
            }
            data.extend_from_slice(&bytes);
        }
        Ok(data)
    }
    async fn json(&self, path: &[&str]) -> Result<Value, AppError> {
        let bytes = self.bytes(&self.api, path, 1 << 20).await?;
        serde_json::from_slice(&bytes).map_err(|_| upstream())
    }
    async fn fetch(
        &self,
        mut repo: Repository,
    ) -> Result<(skills::Source, skills::Files), AppError> {
        let Repository {
            owner,
            name,
            reference,
            subdir,
        } = &mut repo;
        if reference.is_empty() {
            let info = self.json(&["repos", owner, name]).await?;
            *reference = info["default_branch"]
                .as_str()
                .filter(|r| valid_ref(r))
                .ok_or_else(upstream)?
                .to_owned();
        }
        let info = match self
            .json(&["repos", owner, name, "commits", reference])
            .await
        {
            Err(_) if sha(reference) => json!({"sha":reference}),
            other => other?,
        };
        let commit = info["sha"]
            .as_str()
            .filter(|v| sha(v))
            .ok_or_else(upstream)?
            .to_ascii_lowercase();
        if sha(reference) && !commit.eq_ignore_ascii_case(reference) {
            return Err(upstream());
        }
        let tree = match &info["commit"]["tree"]["sha"] {
            Value::Null => None,
            Value::String(v) if sha(v) => Some(v.to_ascii_lowercase()),
            _ => return Err(upstream()),
        };
        let bytes = self
            .bytes(
                &self.zip,
                &[owner, name, "zip", &commit],
                package::MAX_PACKAGE as usize,
            )
            .await?;
        let check = archive::GitCheck {
            commit: commit.clone(),
            tree,
        };
        let folder = subdir.clone();
        let files =
            tokio::task::spawn_blocking(move || archive::unpack(bytes, &folder, Some(check)))
                .await
                .map_err(AppError::internal)??;
        Ok((
            skills::Source {
                kind: "github".into(),
                url: format!("https://github.com/{owner}/{name}"),
                reference: repo.reference,
                subdir: repo.subdir,
                commit,
                auto_update: false,
            },
            files,
        ))
    }
}
async fn fetch(repo: Repository) -> Result<(skills::Source, skills::Files), AppError> {
    tokio::time::timeout(Duration::from_secs(60), Github::configured()?.fetch(repo))
        .await
        .map_err(|_| AppError::new(504, "GitHub 技能同步超时"))?
}

pub(super) async fn install(State(s): State<AppState>, req: Request) -> ApiResult<Value> {
    let body = write::read::<Input>(req).await?;
    let repo = Repository::parse(&body.url, &body.reference, &body.subdir)?;
    let (mut src, files) = fetch(repo).await?;
    src.auto_update = body.auto_update;
    let (mut meta, version) =
        write::imported(&files, &body.tag, body.is_private, "", "", &src.commit)?;
    meta.markdown_url = src.url.clone();
    let skill = skills::install(&s.db, &s.workspace_id, meta, src, &version, files)
        .await
        .map_err(error)?;
    Ok(ok(json!({"skill":skill})))
}
async fn refresh(db: &Database, user: &str, id: &str) -> Result<Value, AppError> {
    let target = skills::sync_target(db, user, id).await.map_err(error)?;
    let result = async {
        let repo = Repository::parse(&target.url, &target.reference, &target.subdir)?;
        let (src, files) = fetch(repo).await?;
        let (meta, version) = write::imported(&files, "", false, "", "", &src.commit)?;
        let update = skills::Update {
            name: meta.name,
            description: meta.description,
            version,
            commit: src.commit,
            files,
        };
        skills::sync_result(db, &target, Ok(update))
            .await
            .map_err(error)
    }
    .await;
    if let Err(err) = &result {
        let failure = SkillError {
            status: err.status,
            reason: "skill_sync_failed",
            message: "同步失败，保留上次安装的版本",
        };
        skills::sync_result(db, &target, Err(failure))
            .await
            .map_err(error)?;
    }
    result
}
pub(super) async fn sync(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let skill = refresh(&s.db, &s.workspace_id, &id).await?;
    Ok(ok(json!({"skill":skill})))
}

pub(crate) fn start_sync(state: &AppState) {
    let db = state.db.clone();
    let user = state.workspace_id.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=db.pool().close_event()=>return,
                _=tokio::time::sleep(Duration::from_secs(6*3600))=>{}
            }
            let Ok(keys) = skills::auto_updates(&db, &user).await else {
                continue;
            };
            for id in keys {
                if db.pool().is_closed() {
                    return;
                }
                if let Err(err) = refresh(&db, &user, &id).await {
                    tracing::warn!(status = err.status, "自动同步 GitHub 技能失败");
                }
            }
        }
    });
}
