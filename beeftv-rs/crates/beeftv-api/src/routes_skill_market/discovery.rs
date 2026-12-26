//! 网页与助手仅复用市场读取能力。安装、复制和投稿均不加入助手操作目录。
use super::transport::Market;
use super::*;
use axum::extract::{Path, Query as Params};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use context::package::MAX_PACKAGE;
use futures::StreamExt;
use reqwest::Method;
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Query {
    q: String,
    page: u32,
    page_size: u32,
    skill_id: String,
    release_id: String,
    path: String,
    offset: usize,
    limit: usize,
}

fn version(raw: &str) -> Option<[u32; 3]> {
    let parts = raw
        .trim()
        .trim_start_matches('v')
        .split('.')
        .map(|s| s.parse().ok())
        .collect::<Option<Vec<u32>>>()?;
    parts.try_into().ok()
}
fn compatibility(data: &mut Value) {
    let mut reasons = data["compatibility"]["reasons"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut status = data["compatibility"]["status"]
        .as_str()
        .unwrap_or("supported")
        .to_owned();
    let mut add = |reason: Value| {
        status = "unsupported".into();
        if !reasons.contains(&reason) {
            reasons.push(reason)
        }
    };
    for required in data["requirements"].as_array().into_iter().flatten() {
        if !supported(required) {
            add(json!(format!(
                "当前工作区尚未验证技能要求的能力：{}",
                required.as_str().unwrap_or_default()
            )))
        }
    }
    let minimum = data["minClientVersion"].as_str().unwrap_or_default().trim();
    if !minimum.is_empty() {
        let current = env!("CARGO_PKG_VERSION");
        let parsed = current.split_once('-').map_or(current, |p| p.0);
        if !version(minimum)
            .zip(version(parsed))
            .is_some_and(|(min, ver)| ver > min || ver == min && !current.contains('-'))
        {
            add(json!("请先更新 BeefTV，再安装这个技能"));
        }
    }
    data["compatibility"] = json!({"status":status,"reasons":reasons});
}

async fn builtin(s: &AppState, id: &str, release: &str) -> Result<Option<Value>> {
    if !skills::default_ids()?.iter().any(|x| x == id) {
        return Ok(None);
    }
    let skill = match skills::get(&s.db, &s.workspace_id, id).await {
        Ok(v) if v["sourceType"] == "builtin" && v["isPrivate"] == false => v,
        Ok(_) => return Ok(None),
        Err(e) if e.status == 404 => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let label = skill["version"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("1.0.0");
    let rid = format!("{id}-{label}");
    if !release.is_empty() && release != rid && release != label {
        return Ok(None);
    }
    let (pkg, _) = skills::read(&s.db, &s.workspace_id, id, skills::Read::Manifest).await?;
    let bytes = package::raw(s, &pkg.pin).await?;
    let author = skill["effectiveUser"]["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("BeefTV 官方");
    Ok(Some(
        json!({"skillId":id,"name":skill["skillName"],"description":skill["description"],"author":author,
        "license":"CC0-1.0","sourceUrl":"https://beeftv.app","versionLabel":label,"releaseId":rid,
        "requirements":[],"showcase":[],"contentHash":pkg.pin.content_hash,"archiveSha256":digest(&bytes),
        "archiveBytes":bytes.len(),"files":pkg.files,"publishedAt":skill["updatedAt"],
        "compatibility":{"status":"supported","reasons":[]},"kind":"skill","verification":"unverified"}),
    ))
}

async fn builtins(s: &AppState, query: &str, catalog: bool) -> Result<Vec<Value>> {
    let q = query.trim().to_lowercase();
    let mut items = Vec::new();
    for id in skills::default_ids()? {
        if let Some(mut release) = builtin(s, id, "").await? {
            if !["name", "description", "author", "skillId"]
                .iter()
                .any(|k| {
                    release[k]
                        .as_str()
                        .is_some_and(|v| v.to_lowercase().contains(&q))
                })
            {
                continue;
            }
            if !catalog && let Some(map) = release.as_object_mut() {
                for key in [
                    "files",
                    "archiveSha256",
                    "archiveBytes",
                    "contentHash",
                    "publishedAt",
                ] {
                    map.remove(key);
                }
            }
            items.push(release)
        }
    }
    Ok(items)
}
impl Market {
    async fn page(&self, q: &str, page: u32, size: u32, catalog: bool) -> Result<Value> {
        let mut url = self.url(if catalog { "catalog" } else { "search" })?;
        url.query_pairs_mut()
            .append_pair("q", q)
            .append_pair("page", &page.to_string())
            .append_pair("pageSize", &size.to_string());
        if !catalog {
            url.query_pairs_mut()
                .append_pair("target", "beeftv")
                .append_pair("capability", "beeftv.canvas");
        }
        let data = self.request(Method::GET, url, "", "", None).await?;
        if !data["items"].is_array() || !data["total"].is_u64() {
            return Err(integrity());
        }
        Ok(data)
    }

    async fn listing(&self, s: Option<&AppState>, q: &Query, catalog: bool) -> Result<Value> {
        if q.q.chars().count() > 200 {
            return Err(invalid());
        }
        let size = match q.page_size {
            1..=100 => q.page_size,
            _ => 20,
        };
        let page = q.page.max(1);
        let local = if let Some(s) = s {
            builtins(s, &q.q, catalog).await?
        } else {
            Vec::new()
        };
        let start = (u64::from(page) - 1) * u64::from(size);
        let mut items = local
            .iter()
            .skip(start as usize)
            .take(size as usize)
            .cloned()
            .collect::<Vec<_>>();
        let remote_start = start.saturating_sub(local.len() as u64);
        let first = (remote_start / u64::from(size) + 1) as u32;
        let mut skip = (remote_start % u64::from(size)) as usize;
        let mut total = 0u64;
        let mut removed = 0u64;
        let mut fallback = false;
        for n in first..=first.saturating_add(1) {
            let result = match self.page(&q.q, n, size, catalog).await {
                Ok(result) => result,
                Err(_) if page == 1 && !local.is_empty() => {
                    fallback = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            total = result["total"].as_u64().ok_or_else(integrity)?;
            for entry in result["items"].as_array().ok_or_else(integrity)? {
                if !entry["skillId"].as_str().is_some_and(valid_id)
                    || !entry["releaseId"].as_str().is_some_and(valid_id)
                {
                    return Err(integrity());
                }
                if local.iter().any(|v| v["skillId"] == entry["skillId"]) {
                    removed += 1;
                    continue;
                }
                if skip != 0 {
                    skip -= 1;
                    continue;
                }
                if items.len() >= size as usize {
                    continue;
                }
                let mut row = package::public_release(entry);
                compatibility(&mut row);
                items.push(row)
            }
            if items.len() >= size as usize || u64::from(n) * u64::from(size) >= total {
                break;
            }
        }
        Ok(
            json!({"items":items,"total":total.saturating_sub(removed).saturating_add(local.len() as u64),
            "page":page,"pageSize":size,"target":"beeftv","fallback":fallback}),
        )
    }
    async fn release(&self, id: &str, release: &str) -> Result<Value> {
        if !valid_id(id) || !valid_id(release) {
            return Err(invalid());
        }
        let mut data = self
            .get(&format!("skills/{id}/releases/{release}"), "")
            .await?;
        if data["skillId"] != id || data["releaseId"] != release {
            return Err(integrity());
        }
        transport::verify(&data)?;
        compatibility(&mut data);
        Ok(data)
    }
    async fn file(&self, local: Option<&AppState>, q: Query, data: Value) -> Result<Value> {
        let item = data["files"]
            .as_array()
            .and_then(|files| files.iter().find(|v| v["path"] == q.path))
            .ok_or_else(|| AppError::not_found("此发布版本不包含该文件"))?;
        let total = item["size"]
            .as_u64()
            .filter(|n| *n <= MAX_PACKAGE)
            .ok_or_else(integrity)?;
        if q.offset > total as usize {
            return Err(invalid());
        }
        let mut stream = if let Some(state) = local {
            let (pkg, _) = skills::read(
                &state.db,
                &state.workspace_id,
                &q.skill_id,
                skills::Read::File(q.path.clone()),
            )
            .await?;
            futures::stream::once(async move { Ok(axum::body::Bytes::from(pkg.selected)) }).boxed()
        } else {
            let mut url = self.url(&format!(
                "skills/{}/releases/{}/file",
                q.skill_id, q.release_id
            ))?;
            url.query_pairs_mut().append_pair("path", &q.path);
            self.stream(url, "", total)
                .await?
                .bytes_stream()
                .map(|part| part.map_err(|_| unavailable()))
                .boxed()
        };
        let mut digest = Sha256::new();
        let end = (q.offset + if q.limit == 0 { 32768 } else { q.limit }).min(total as usize);
        let mut data = Vec::with_capacity(end - q.offset);
        let mut offset = 0;
        let mut text = true;
        let mut carry = Vec::new();
        while let Some(next_chunk) = stream.next().await {
            let chunk = next_chunk?;
            let next = offset + chunk.len();
            if next > total as usize {
                return Err(integrity());
            }
            digest.update(&chunk);
            if text {
                carry.extend_from_slice(&chunk);
                match std::str::from_utf8(&carry) {
                    Ok(_) => carry.clear(),
                    Err(e) if e.error_len().is_none() => {
                        carry.drain(..e.valid_up_to());
                    }
                    Err(_) => text = false,
                }
            }
            let start = q.offset.saturating_sub(offset);
            let stop = end.saturating_sub(offset).min(chunk.len());
            if start < stop {
                data.extend_from_slice(&chunk[start..stop]);
            }
            offset = next;
        }
        if offset != total as usize || item["sha256"] != hex::encode(digest.finalize()) {
            return Err(integrity());
        }
        let (encoding, content) = if text && carry.is_empty() {
            let length = match std::str::from_utf8(&data) {
                Ok(_) => data.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(_) => return Err(invalid()),
            };
            data.truncate(length);
            (
                "utf-8",
                String::from_utf8(data.clone()).map_err(|_| invalid())?,
            )
        } else {
            ("base64", STANDARD.encode(&data))
        };
        let next = q.offset + data.len();
        Ok(
            json!({"file":item,"encoding":encoding,"content":content,"offset":q.offset,"nextOffset":next,"eof":next==offset}),
        )
    }
    async fn resolve(&self, state: Option<&AppState>, op: &str, q: Query) -> Result<Value> {
        if op == "skill.market.search" {
            return self.listing(state, &q, false).await;
        }
        if !valid_id(&q.skill_id) || !valid_id(&q.release_id) {
            return Err(invalid());
        }
        let builtin = if let Some(s) = state {
            builtin(s, &q.skill_id, &q.release_id).await?
        } else {
            None
        };
        let (local, release) = if let Some(rel) = builtin {
            (state, rel)
        } else {
            (None, self.release(&q.skill_id, &q.release_id).await?)
        };
        if op == "skill.market.get" {
            return Ok(package::public_release(&release));
        }
        if op != "skill.market.file"
            || !package::data_path(&q.path)
            || q.limit > 65536
            || (1..4).contains(&q.limit)
        {
            return Err(invalid());
        }
        tokio::time::timeout(Duration::from_secs(45), self.file(local, q, release))
            .await
            .map_err(|_| unavailable())?
    }
    #[cfg(test)]
    async fn execute(&self, op: &str, mut q: Query) -> Result<Value> {
        if q.page_size == 0 {
            q.page_size = 10;
        }
        self.resolve(None, op, q).await
    }
}

pub(crate) async fn operation(
    s: &AppState,
    op: &str,
    args: &Value,
) -> std::result::Result<Value, AppError> {
    let result = async {
        let mut q: Query = serde_json::from_value(args.clone()).map_err(|_| invalid())?;
        if q.q.len() > 200 || q.page_size > 20 {
            return Err(invalid());
        }
        if q.page_size == 0 {
            q.page_size = 10;
        }
        Market::configured()?.resolve(Some(s), op, q).await
    }
    .await;
    result.map_err(|e| *e.error)
}
pub(super) async fn search(State(s): State<AppState>, Params(q): Params<Query>) -> Reply {
    Ok(ok(Market::configured()?
        .listing(Some(&s), &q, false)
        .await?))
}
pub(super) async fn catalog(State(s): State<AppState>, Params(q): Params<Query>) -> Reply {
    Ok(ok(Market::configured()?
        .listing(Some(&s), &q, true)
        .await?))
}
pub(super) async fn detail(
    State(s): State<AppState>,
    Path((skill_id, release_id)): Path<(String, String)>,
) -> Reply {
    let q = Query {
        skill_id,
        release_id,
        ..Default::default()
    };
    Ok(ok(Market::configured()?
        .resolve(Some(&s), "skill.market.get", q)
        .await?))
}
pub(super) async fn file(
    State(s): State<AppState>,
    Path((skill_id, release_id)): Path<(String, String)>,
    Params(input): Params<Query>,
) -> Reply {
    let q = Query {
        skill_id,
        release_id,
        limit: 32768,
        ..input
    };
    Ok(ok(Market::configured()?
        .resolve(Some(&s), "skill.market.file", q)
        .await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Install {
    skill_id: String,
    release_id: String,
}
pub(super) async fn install(State(s): State<AppState>, req: Request) -> Reply {
    let input: Install = payload(req, 4096).await?;
    if !valid_id(&input.skill_id) || !valid_id(&input.release_id) {
        return Err(invalid());
    }
    let _guard = writing(&s).await?;
    let skill = if builtin(&s, &input.skill_id, &input.release_id)
        .await?
        .is_some()
    {
        skills::set_state(
            &s.db,
            &s.workspace_id,
            &input.skill_id,
            skills::State::Added(true),
        )
        .await?
    } else {
        let hub = Market::configured()?;
        let mut release = hub.release(&input.skill_id, &input.release_id).await?;
        if release["compatibility"]["status"] == "unsupported" {
            return Err(err(
                400,
                "unsupported_skill",
                "该技能与当前客户端或工作区能力不兼容",
            ));
        }
        if !release["requirements"].is_array()
            || !release["archiveBytes"].is_u64()
            || !release["name"]
                .as_str()
                .is_some_and(|s| (1..=80).contains(&s.trim().chars().count()))
            || !release["description"]
                .as_str()
                .is_some_and(|s| (1..=1024).contains(&s.trim().chars().count()))
        {
            return Err(integrity());
        }
        let archive = hub
            .archive(release["downloadUrl"].as_str().ok_or_else(integrity)?, "")
            .await?;
        let files = package::verify(archive, &release, &release["files"], false).await?;
        if release["sourceUrl"].as_str().is_none_or(|s| s.is_empty()) {
            release["sourceUrl"] = json!(format!("{}/skills/{}", hub.base(), input.skill_id));
        }
        skills::install_market(
            &s.db,
            &s.workspace_id,
            package::public_release(&release),
            &hub.fingerprint(),
            files,
        )
        .await?
    };
    Ok(ok(json!({"skill":skill})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Fork {
    skill_id: String,
}
pub(super) async fn fork(State(s): State<AppState>, req: Request) -> Reply {
    let args: Fork = payload(req, 4096).await?;
    let skill = skills::fork_market(&s.db, &s.workspace_id, &args.skill_id).await?;
    Ok(ok(json!({"skill":skill})))
}

#[cfg(test)]
mod tests {
    use super::super::transport::verify_pinned;
    use super::*;
    use axum::{Json, Router, extract::Query as Params, routing::get};
    use std::collections::BTreeMap;

    #[test]
    fn signature_must_cover_the_exact_market_version_and_manifest() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let pair = Ed25519KeyPair::from_seed_unchecked(&[17; 32]).unwrap();
        let keys = BTreeMap::from([(
            "fixture".into(),
            STANDARD.encode(pair.public_key().as_ref()),
        )]);
        let mut release =
            json!({"skillId":"film","releaseId":"first","files":[{"path":"SKILL.md","size":10}]});
        let payload = release.to_string();
        let sig = pair.sign(payload.as_bytes());
        release["attestation"] = json!({"algorithm":"Ed25519","keyId":"fixture",
            "payload":STANDARD.encode(payload.as_bytes()),"signature":STANDARD.encode(sig.as_ref())});
        assert!(verify_pinned(&release, &keys).is_ok());
        release["files"][0]["size"] = json!(11);
        assert!(verify_pinned(&release, &keys).is_err());
    }

    #[tokio::test]
    async fn public_market_validates_release_and_whole_file_before_slicing() {
        let data = "绘画检查";
        let hash = hex::encode(Sha256::digest(data.as_bytes()));
        let routes=Router::new()
            .route("/v1/search",get(|Params(q):Params<BTreeMap<String,String>>|async move{
                assert_eq!(q["target"],"beeftv");
                assert_eq!(q["q"],"角色");
                assert_eq!(q["pageSize"],"10");
                Json(json!({"success":true,"data":{"total":1,"items":[{"skillId":"draw","releaseId":"v1"}]}}))
            }))
            .route("/v1/skills/draw/releases/v1",get(move||async move{
                Json(json!({"success":true,"data":{"skillId":"draw","releaseId":"v1","files":[
                    {"path":"SKILL.md","size":data.len(),"sha256":hash},
                    {"path":"bad.txt","size":data.len(),"sha256":"wrong"}
                ]}}))
            }))
            .route("/v1/skills/draw/releases/v1/file",get(||async{"绘画检查"}))
            .route("/v1/skills/draw/releases/other",get(||async{Json(json!({"success":true,"data":{"skillId":"other","releaseId":"v1"}}))}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let service =
            Market::new(&format!("http://{}/v1", listener.local_addr().unwrap())).unwrap();
        let host = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let list = service
            .execute(
                "skill.market.search",
                Query {
                    q: "角色".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(list["items"][0]["skillId"], "draw");
        let req = || Query {
            skill_id: "draw".into(),
            release_id: "v1".into(),
            path: "SKILL.md".into(),
            offset: 3,
            limit: 5,
            ..Default::default()
        };
        assert_eq!(
            service.execute("skill.market.get", req()).await.unwrap()["releaseId"],
            "v1"
        );
        let slice = service.execute("skill.market.file", req()).await.unwrap();
        assert_eq!(slice["content"], "画");
        assert_eq!(slice["nextOffset"], 6);
        assert_eq!(slice["eof"], false);
        for (path, offset, status) in [
            ("SKILL.md", 1, 400),
            ("bad.txt", 0, 502),
            ("../SKILL.md", 0, 400),
        ] {
            let err = service
                .execute(
                    "skill.market.file",
                    Query {
                        path: path.into(),
                        offset,
                        ..req()
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(err.status, status);
        }
        assert_eq!(
            service
                .execute(
                    "skill.market.get",
                    Query {
                        release_id: "other".into(),
                        ..req()
                    }
                )
                .await
                .unwrap_err()
                .status,
            502
        );
        host.abort();
    }
}
