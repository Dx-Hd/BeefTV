//! skills.sh 公共目录。站点固定，缓存跟随当前工作区，离线结果显式标记来源。
use super::*;
use axum::extract::Query;
use beeftv_providers::{client::SafeHttpClient, outbound::OutboundPolicy};
use futures::{StreamExt, stream};
use regex::Regex;
use reqwest::{
    Method,
    header::{ACCEPT, HeaderMap, HeaderValue, USER_AGENT},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::LazyLock,
};
use url::Url;

const SNAPSHOT: &[u8] = include_bytes!("../../../../../backend/internal/skills/market_skills.json");
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    source: String,
    skill_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    installs: u64,
    #[serde(default)]
    is_official: bool,
}
impl Entry {
    fn id(&self) -> String {
        format!("{}/{}", self.source, self.skill_id)
    }
    fn valid(&self) -> bool {
        valid_key(&self.id()) && self.name.len() <= 512
    }
}
fn valid_key(id: &str) -> bool {
    id.split('/').count() == 3 && id.split('/').all(valid_id)
}
fn parse_list(entries: Value) -> Vec<Entry> {
    let mut seen = HashSet::new();
    entries
        .as_array()
        .into_iter()
        .flatten()
        .take(5000)
        .filter_map(|row| serde_json::from_value::<Entry>(row.clone()).ok())
        .filter(|entry| entry.valid() && seen.insert(entry.id()))
        .collect()
}
fn snapshot() -> Result<Vec<Entry>> {
    let rows = parse_list(serde_json::from_slice(SNAPSHOT).map_err(|_| unavailable())?);
    if rows.is_empty() {
        Err(unavailable())
    } else {
        Ok(rows)
    }
}

struct Directory {
    client: SafeHttpClient,
    base: String,
}
impl Directory {
    fn new() -> Result<Self> {
        let mock = std::env::var("CANVAS_PUBLIC_SKILLS_TEST_SERVER").unwrap_or_default();
        let (base, allow) = if mock.is_empty() {
            ("https://www.skills.sh".to_owned(), Vec::new())
        } else {
            let port = mock
                .strip_prefix("http://127.0.0.1:")
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|v| *v != 0)
                .ok_or_else(unavailable)?;
            (format!("http://127.0.0.1:{port}"), vec!["127.0.0.1".into()])
        };
        let client = SafeHttpClient::new(OutboundPolicy {
            allow_private_upstreams: false,
            allowed_private_hosts: allow,
        })
        .and_then(|client| client.for_origin(&base))
        .map_err(|_| unavailable())?;
        Ok(Self { base, client })
    }
    async fn fetch(&self, path: &str, q: Option<&str>, limit: usize) -> Result<Vec<u8>> {
        let mut url = Url::parse(&format!("{}/{}", self.base, path)).map_err(|_| invalid())?;
        if let Some(query) = q {
            url.query_pairs_mut()
                .append_pair("q", query)
                .append_pair("limit", "40");
        }
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("BeefTV-Skills"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static(if q.is_some() {
                "application/json"
            } else {
                "text/html"
            }),
        );
        tokio::time::timeout(Duration::from_secs(8), async {
            let resp = self
                .client
                .send_json(Method::GET, url.as_str(), headers, None)
                .await
                .map_err(|_| unavailable())?;
            if !resp.status().is_success() {
                return Err(unavailable());
            }
            transport::limited(resp, limit).await
        })
        .await
        .map_err(|_| unavailable())?
    }
    async fn featured(&self) -> Result<Vec<Entry>> {
        let bytes = self.fetch("", None, 8 << 20).await?;
        let text = std::str::from_utf8(&bytes).map_err(|_| integrity())?;
        let suffix = if let Some((_, data)) = text.split_once("initialSkills\\\":") {
            data.replace("\\\"", "\"").replace("\\\\", "\\")
        } else {
            text.split_once("\"initialSkills\":")
                .ok_or_else(integrity)?
                .1
                .to_owned()
        };
        let mut parser = serde_json::Deserializer::from_str(&suffix);
        let list = parse_list(Value::deserialize(&mut parser).map_err(|_| integrity())?);
        if list.is_empty() {
            Err(integrity())
        } else {
            Ok(list)
        }
    }
    async fn popular(&self, s: &AppState) -> Result<(Vec<Entry>, bool)> {
        let cached = db::cache(&s.db, &s.workspace_id, &self.base, "popular").await?;
        if let Some((value, true)) = &cached {
            let items = parse_list(value["items"].clone());
            if !items.is_empty() {
                return Ok((items, value["fallback"] == true));
            }
        }
        let (list, fallback) = match self.featured().await {
            Ok(items) => (items, false),
            Err(_) => {
                let old = cached
                    .map(|(mut v, _)| parse_list(v["items"].take()))
                    .unwrap_or_default();
                (if old.is_empty() { snapshot()? } else { old }, true)
            }
        };
        db::save_cache(
            &s.db,
            &s.workspace_id,
            &self.base,
            "popular",
            &json!({"items":list,"fallback":fallback}),
            if fallback { 300 } else { 6 * 3600 },
        )
        .await?;
        Ok((list, fallback))
    }
    async fn query(&self, q: &str) -> Result<Vec<Entry>> {
        let raw = self.fetch("api/search", Some(q), 2 << 20).await?;
        let mut data: Value = serde_json::from_slice(&raw).map_err(|_| integrity())?;
        if !data["skills"].is_array() {
            return Err(integrity());
        }
        Ok(parse_list(data["skills"].take()))
    }
    async fn descriptions(&self, s: &AppState) -> Result<BTreeMap<String, String>> {
        let cached = db::cache(&s.db, &s.workspace_id, &self.base, "about").await?;
        if let Some((value, true)) = cached {
            serde_json::from_value(value).map_err(|_| integrity())
        } else {
            Ok(BTreeMap::new())
        }
    }
}

fn top(rows: Vec<Entry>) -> Vec<Entry> {
    let mut counts = HashMap::new();
    rows.into_iter()
        .filter(|r| {
            let count = counts.entry(r.source.clone()).or_insert(0usize);
            *count += 1;
            *count <= 4
        })
        .take(60)
        .collect()
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Search {
    q: String,
}
pub(super) async fn search(State(s): State<AppState>, Query(input): Query<Search>) -> Reply {
    let q = input.q.trim().to_lowercase();
    if q.chars().count() > 200 {
        return Err(invalid());
    }
    let directory = Directory::new()?;
    let (popular, mut fallback) = directory.popular(&s).await?;
    let mut items = if q.is_empty() {
        top(popular)
    } else {
        popular
            .into_iter()
            .filter(|r| {
                format!("{} {} {}", r.name, r.source, r.skill_id)
                    .to_lowercase()
                    .contains(&q)
            })
            .collect()
    };
    if q.chars().count() >= 2 {
        match directory.query(&q).await {
            Err(_) => fallback = true,
            Ok(rows) => {
                let mut seen = items.iter().map(Entry::id).collect::<HashSet<_>>();
                items.extend(rows.into_iter().filter(|e| seen.insert(e.id())));
            }
        }
    }
    if items.is_empty() && fallback {
        items = top(snapshot()?)
    }
    let about = directory.descriptions(&s).await?;
    let items=items.into_iter().take(60).map(|r|{
        let id=r.id();
        let name=if r.name.trim().is_empty(){&r.skill_id}else{r.name.trim()};
        json!({"id":id,"name":name,"skillId":r.skill_id,"source":r.source,"sourceUrl":format!("https://github.com/{}",r.source),
            "installs":r.installs,"isOfficial":r.is_official,"description":about.get(&id).map(String::as_str).unwrap_or("")})
    }).collect::<Vec<_>>();
    Ok(ok(
        json!({"total":items.len(),"items":items,"fallback":fallback,
        "notice":if fallback{"公共技能目录暂时不可用，当前显示缓存或内置热门技能快照。"}else{""}}),
    ))
}

#[derive(Deserialize)]
struct About {
    ids: Vec<String>,
}
pub(super) async fn about(State(s): State<AppState>, req: Request) -> Reply {
    static META: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<meta\s+name=["']description["']\s+content=["']([^"']{1,4096})["']"#)
            .unwrap()
    });
    let input: About = payload(req, 32768).await?;
    let ids = input
        .ids
        .into_iter()
        .map(|k| k.trim().to_owned())
        .filter(|k| valid_key(k))
        .collect::<HashSet<_>>();
    if ids.len() > 60 {
        return Err(invalid());
    }
    let directory = Directory::new()?;
    let cached = directory.descriptions(&s).await?;
    let missing = ids
        .iter()
        .filter(|id| !cached.contains_key(*id))
        .cloned()
        .collect::<Vec<_>>();
    let service = &directory;
    let updates = stream::iter(missing)
        .map(|id| async move {
            let bytes = service.fetch(&id, None, 4 << 20).await.ok()?;
            let html = std::str::from_utf8(&bytes).ok()?;
            let text = html_escape::decode_html_entities(META.captures(html)?.get(1)?.as_str())
                .trim()
                .to_owned();
            (!text.is_empty() && !transport::sensitive(&text)).then_some((id, text))
        })
        .buffer_unordered(6)
        .filter_map(std::future::ready)
        .collect::<BTreeMap<_, _>>()
        .await;
    let out = ids
        .iter()
        .filter_map(|k| {
            updates
                .get(k)
                .or_else(|| cached.get(k))
                .map(|v| (k, v.clone()))
        })
        .collect::<BTreeMap<_, _>>();
    if !updates.is_empty() {
        let _guard = writing(&s).await?;
        let mut fresh = directory.descriptions(&s).await?;
        if fresh.len() + updates.len() > 2000 {
            fresh.clear()
        }
        fresh.extend(updates);
        db::save_cache(
            &s.db,
            &s.workspace_id,
            &directory.base,
            "about",
            &json!(fresh),
            30 * 24 * 3600,
        )
        .await?;
    }
    Ok(ok(json!({"about":out})))
}
