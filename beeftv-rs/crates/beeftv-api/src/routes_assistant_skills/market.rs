//! 技能市场只接受服务端配置的固定基址。文件按发布清单验完整哈希后才返回指定区间。
use base64::{Engine as _, engine::general_purpose::STANDARD};
use beeftv_core::{AppError, ErrorReason};
use beeftv_db::repo_skill_context::package::{MAX_PACKAGE, valid_path};
use beeftv_providers::client::SafeHttpClient;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env};
use url::Url;

type Result<T> = std::result::Result<T, AppError>;
const DEFAULT: &str = "https://beeftv.app/api/beeftv/skillhub/v1";

fn err(status: u16, reason: &str, msg: &str) -> AppError {
    AppError::new(status, msg).with_reason(ErrorReason::Custom(reason.into()))
}
fn unavailable() -> AppError {
    err(503, "market_unavailable", "技能市场暂时无法连接")
}
fn invalid() -> AppError {
    err(400, "invalid_market_query", "技能市场查询参数无效")
}
fn integrity() -> AppError {
    err(502, "file_integrity", "技能市场返回内容与指定版本不符")
}
fn valid_id(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.len() <= 128
        && s.bytes()
            .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'.' | b'-' | b'_'))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    q: String,
    page: u32,
    page_size: u32,
    skill_id: String,
    release_id: String,
    path: String,
    offset: usize,
    limit: usize,
}

struct Market {
    base: Url,
    client: SafeHttpClient,
}
impl Market {
    fn new(base: &str) -> Result<Self> {
        let url =
            Url::parse(&format!("{}/", base.trim_end_matches('/'))).map_err(|_| unavailable())?;
        let local = url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if !(local || url.scheme() == "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query().is_some()
            || !url.has_host()
        {
            return Err(unavailable());
        }
        let client = SafeHttpClient::from_env()
            .and_then(|c| c.for_origin(url.as_str()))
            .map_err(|_| unavailable())?;
        Ok(Self { base: url, client })
    }
    async fn get(&self, url: Url, max: u64) -> Result<reqwest::Response> {
        let resp = self
            .client
            .send_json(reqwest::Method::GET, url.as_str(), Default::default(), None)
            .await
            .map_err(|_| unavailable())?;
        let status = resp.status().as_u16();
        if status != 200 {
            let status = if matches!(status, 400 | 401 | 403 | 404 | 409 | 422 | 429 | 503) {
                status
            } else {
                502
            };
            return Err(err(
                status,
                "market_request_failed",
                "技能市场请求失败，请检查发布版本或稍后重试",
            ));
        }
        if resp.content_length().is_some_and(|n| n > max) {
            return Err(integrity());
        }
        Ok(resp)
    }

    async fn json(&self, url: Url) -> Result<Value> {
        const MAX: u64 = 2 << 20;
        let mut resp = self.get(url, MAX).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > MAX as usize {
                return Err(integrity());
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut data: Value = serde_json::from_slice(&bytes).map_err(|_| integrity())?;
        if data["success"] != true || !data["data"].is_object() {
            return Err(integrity());
        }
        Ok(data["data"].take())
    }

    async fn execute(&self, op: &str, q: Query) -> Result<Value> {
        if op == "skill.market.search" {
            if q.q.len() > 200 || q.page_size > 20 {
                return Err(invalid());
            }
            let mut url = self.base.join("search").map_err(|_| invalid())?;
            url.query_pairs_mut()
                .append_pair("q", &q.q)
                .append_pair("target", "beeftv")
                .append_pair("page", &q.page.max(1).to_string())
                .append_pair(
                    "pageSize",
                    &if q.page_size == 0 { 10 } else { q.page_size }.to_string(),
                )
                .append_pair("capability", "beeftv.canvas");
            let data = self.json(url).await?;
            if !data["items"].is_array() || !data["total"].is_u64() {
                return Err(integrity());
            }
            return Ok(data);
        }
        if !valid_id(&q.skill_id) || !valid_id(&q.release_id) {
            return Err(invalid());
        }
        if op == "skill.market.file"
            && (!valid_path(&q.path) || q.limit > 65536 || (1..4).contains(&q.limit))
        {
            return Err(invalid());
        }
        let path = format!("skills/{}/releases/{}", q.skill_id, q.release_id);
        let data = self
            .json(self.base.join(&path).map_err(|_| invalid())?)
            .await?;
        if data["skillId"] != q.skill_id || data["releaseId"] != q.release_id {
            return Err(integrity());
        }
        verify(&data)?;
        if op == "skill.market.get" {
            return Ok(data);
        }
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
        let mut url = self
            .base
            .join(&format!("{path}/file"))
            .map_err(|_| invalid())?;
        url.query_pairs_mut().append_pair("path", &q.path);
        let mut resp = self.get(url, total).await?;
        let mut digest = Sha256::new();
        let end = (q.offset + if q.limit == 0 { 32768 } else { q.limit }).min(total as usize);
        let mut data = Vec::with_capacity(end - q.offset);
        let mut offset = 0;
        let mut text = true;
        let mut carry = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| unavailable())? {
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
}

fn verify(release: &Value) -> Result<()> {
    let raw = env::var("BEEFTV_SKILLHUB_TRUSTED_KEYS").unwrap_or_default();
    if raw.is_empty() && env::var("BEEFTV_SKILLHUB_REQUIRE_SIGNATURE").as_deref() != Ok("true") {
        return Ok(());
    }
    let keys: BTreeMap<String, String> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
    verify_pinned(release, &keys)
}

fn verify_pinned(release: &Value, keys: &BTreeMap<String, String>) -> Result<()> {
    let att = &release["attestation"];
    if att["algorithm"] != "Ed25519" {
        return Err(integrity());
    }
    let key = keys
        .get(att["keyId"].as_str().ok_or_else(integrity)?)
        .ok_or_else(integrity)?;
    let decode = |raw: &str| STANDARD.decode(raw).map_err(|_| integrity());
    let payload = decode(att["payload"].as_str().ok_or_else(integrity)?)?;
    let signature = decode(att["signature"].as_str().ok_or_else(integrity)?)?;
    UnparsedPublicKey::new(&ED25519, decode(key)?)
        .verify(&payload, &signature)
        .map_err(|_| integrity())?;
    let mut signed: Value = serde_json::from_slice(&payload).map_err(|_| integrity())?;
    let mut actual = release.clone();
    if !signed["attestation"].is_null() {
        return Err(integrity());
    }
    for item in [&mut actual, &mut signed] {
        let map = item.as_object_mut().ok_or_else(integrity)?;
        map.remove("attestation");
        map.remove("compatibility");
    }
    if actual != signed {
        return Err(integrity());
    }
    Ok(())
}

pub(super) async fn operation(op: &str, args: &Value) -> Result<Value> {
    let q: Query = serde_json::from_value(args.clone()).map_err(|_| invalid())?;
    let base = env::var("BEEFTV_SKILLHUB_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT.into());
    Market::new(&base)?.execute(op, q).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Query as Params, routing::get};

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
