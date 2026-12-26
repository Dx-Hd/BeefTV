use super::*;
use axum::{
    Json,
    extract::{FromRequest, Multipart, Request as HttpRequest, State},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read, Write},
    sync::Arc,
};
use tokio::sync::Mutex;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const ACCESS: &str = "mock-publishing-only-not-real";
pub const DEVICE: &str = "fixture-pending-device";
fn sha(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes.as_ref()))
}
fn success(data: Value) -> Response {
    Json(json!({"success":true,"data":data})).into_response()
}
fn failure(status: StatusCode, reason: &str) -> Response {
    (status,Json(json!({"success":false,"error":{"code":reason,"message":format!("do not expose {ACCESS} or {DEVICE}")}}))).into_response()
}
fn package(content: &[(&str, &[u8])]) -> (Vec<u8>, Value) {
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    out.set_comment("canonical-version".to_owned());
    let mut hash = Sha256::new();
    let mut manifest = Vec::new();
    for (name, body) in content {
        out.start_file(
            *name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        out.write_all(body).unwrap();
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(body);
        hash.update([0]);
        manifest.push(
            json!({"path":name,"sha256":sha(body),"size":body.len(),"mimeType":"text/markdown"}),
        );
    }
    let raw = out.finish().unwrap().into_inner();
    let meta = json!({"archiveBytes":raw.len(),"archiveSha256":sha(&raw),"contentHash":hex::encode(hash.finalize()),"files":manifest});
    (raw, meta)
}

fn release(version: &str) -> (Vec<u8>, Value, Vec<u8>) {
    let entry = format!("# 技能\n\nRelease {version}").into_bytes();
    let (zip, mut item) = package(&[
        ("SKILL.md", &entry),
        ("references/example.txt", b"first reference"),
    ]);
    item.as_object_mut().unwrap().extend(json!({
        "skillId":"market-demo","releaseId":version,"versionLabel":version,"name":"Demo","description":"Market test",
        "author":"Demo author","publishedAt":"2020-01-01T00:00:00Z","license":"MIT","requirements":["beeftv.canvas"],
        "sourceUrl":"https://example.org/credits","showcase":[],"downloadUrl":format!("archives/{version}")
    }).as_object().unwrap().clone());
    match version {
        "wrong-id" => item["skillId"] = json!("another"),
        "wrong-digest" => item["archiveSha256"] = json!("0".repeat(64)),
        "bad-file" => item["files"][1]["sha256"] = json!("0".repeat(64)),
        "untrusted" => item["downloadUrl"] = json!("https://example.invalid/archive"),
        "unknown" => item["requirements"] = json!(["future.unreleased"]),
        "future" => item["minClientVersion"] = json!("9999.0.0"),
        _ => {}
    }
    (zip, item, entry)
}
#[derive(Default)]
pub struct Hub {
    pub origin: String,
    pub polls: usize,
    pub creates: usize,
    pub uploads: usize,
    pub submits: usize,
    pub revoked: usize,
    pub downloads: usize,
    pub visits: usize,
    pub about: usize,
    pub private_calls: usize,
    pub last_key: String,
    pub phase: String,
    draft: Value,
    archive: Vec<u8>,
}
impl Hub {
    fn canonical(&mut self, entry: &[u8]) {
        let (bytes, data) = package(&[("SKILL.md", entry)]);
        self.archive = bytes;
        self.draft
            .as_object_mut()
            .unwrap()
            .extend(data.as_object().unwrap().clone());
        self.draft["revision"] = json!(self.draft["revision"].as_u64().unwrap() + 1);
    }
    fn preview(&self) -> Value {
        let rev = self.draft["revision"].as_u64().unwrap();
        json!({"submissionId":"draft-one","revision":rev,"metadata":self.draft["metadata"],"files":self.draft["files"],
            "author":"online-author","warnings":[],"previewDigest":format!("preview-{rev}")})
    }
}
pub async fn serve(State(hub): State<Arc<Mutex<Hub>>>, req: HttpRequest) -> Response {
    let mut state = hub.lock().await;
    state.visits += 1;
    let path = req.uri().path().to_owned();
    let route = path.as_str();
    let query = req.uri().query().unwrap_or("").to_owned();
    let verb = req.method().clone();
    let key = req
        .headers()
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if route.starts_with("/hub/submissions") || route == "/hub/authorizations/revoke" {
        assert_eq!(bearer, format!("Bearer {ACCESS}"));
        state.private_calls += 1;
    } else {
        assert!(bearer.is_empty())
    }
    if let Some(action) = route.strip_prefix("/control/") {
        state.phase = action.into();
        if action == "changed" {
            state.draft["metadata"]["name"] = json!("云端改写");
            state.canonical(b"# Cloud\n\nEdited online");
        }
        return Json(json!({"creates":state.creates,"uploads":state.uploads,"submits":state.submits,
            "downloads":state.downloads,"revocations":state.revoked,"about":state.about,"polls":state.polls})).into_response();
    }
    if route == "/" {
        if state.phase == "offline" {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        return r#"header initialSkills\":[{\"source\":\"demo/tools\",\"skillId\":\"demo\",\"name\":\"Demo\",\"installs\":7,\"isOfficial\":true}] footer"#.into_response();
    }
    if route == "/api/search" {
        if state.phase == "offline" {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        assert!(query.contains("limit=40"));
        return Json(json!({"skills":[{"source":"demo/tools","skillId":"demo","name":"Demo"},
            {"source":"second/repo","skillId":"demo","name":"Demo 2"},{"source":"../bad","skillId":"oops"}]})).into_response();
    }
    if route == "/demo/tools/demo" {
        state.about += 1;
        return r#"<html><meta name="description" content="Sample &amp; extra"></html>"#
            .into_response();
    }
    if route == "/hub/search" || route == "/hub/catalog" {
        if route.ends_with("search") {
            assert!(query.contains("capability=beeftv.canvas"));
            assert!(query.contains("target=beeftv"))
        }
        if query.contains("limited") {
            let mut res = failure(StatusCode::TOO_MANY_REQUESTS, "server_busy");
            res.headers_mut()
                .insert("retry-after", "19".parse().unwrap());
            return res;
        }
        if state.phase == "offline" {
            return failure(StatusCode::SERVICE_UNAVAILABLE, "offline");
        }
        return success(json!({"items":[release("v1").1],"total":1}));
    }
    if let Some(version) = route.strip_prefix("/hub/skills/market-demo/releases/") {
        if let Some(rev) = version.strip_suffix("/file") {
            if state.phase == "corrupt" {
                return b"wrong".to_vec().into_response();
            }
            assert!(query.contains("path=SKILL.md"));
            return release(rev).2.into_response();
        }
        return success(release(version).1);
    }
    if let Some(version) = route.strip_prefix("/hub/archives/") {
        state.downloads += 1;
        return release(version).0.into_response();
    }
    if route == "/hub/authorizations" {
        return success(
            json!({"deviceCode":DEVICE,"userCode":"ABCD","verificationUrl":format!("{}/skills/verify",state.origin),"expiresIn":600,"interval":5}),
        );
    }
    if route == "/hub/authorizations/token" {
        state.polls += 1;
        let data: Value =
            serde_json::from_slice(&to_bytes(req.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(data["deviceCode"], DEVICE);
        if state.polls == 1 {
            return failure(StatusCode::BAD_REQUEST, "authorization_pending");
        }
        return success(json!({"accessToken":ACCESS,"expiresIn":1800}));
    }
    if route == "/hub/authorizations/revoke" {
        if state.phase == "deny-revoke" {
            return failure(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
        state.revoked += 1;
        return success(json!({}));
    }
    if route == "/hub/submissions" {
        if verb == "GET" {
            return success(json!({"items":[state.draft]}));
        }
        let mut meta: Value =
            serde_json::from_slice(&to_bytes(req.into_body(), 64000).await.unwrap()).unwrap();
        assert!(meta.get("skillId").is_none());
        meta["skillId"] = json!("assigned-remote");
        assert!(key.ends_with("-create"));
        state.last_key = key;
        state.creates += 1;
        state.draft = json!({"status":"draft","submissionId":"draft-one","revision":1,"files":[],"metadata":meta});
        return success(state.draft.clone());
    }
    if let Some(suffix) = route.strip_prefix("/hub/submissions/draft-one") {
        return match suffix {
            "" => success(state.draft.clone()),
            "/uploads" => {
                let mut form = Multipart::from_request(req, &()).await.unwrap();
                let mut file = None;
                while let Some(field) = form.next_field().await.unwrap() {
                    if field.name() == Some("file") {
                        file = Some(field.bytes().await.unwrap())
                    } else {
                        assert_eq!(field.name(), Some("revision"));
                        assert_eq!(field.text().await.unwrap(), "1")
                    }
                }
                let raw = file.unwrap();
                let mut zip = ZipArchive::new(Cursor::new(raw.clone())).unwrap();
                let mut entry = Vec::new();
                zip.by_name("SKILL.md")
                    .unwrap()
                    .read_to_end(&mut entry)
                    .unwrap();
                state.canonical(&entry);
                assert_ne!(state.archive.as_slice(), &raw[..]);
                state.uploads += 1;
                if state.phase == "lost-upload" {
                    return failure(StatusCode::BAD_GATEWAY, "upload_response_lost");
                }
                success(state.draft.clone())
            }
            "/validate" => success(state.draft.clone()),
            "/preview" => success(state.preview()),
            "/archive" => {
                if state.phase == "corrupt" {
                    b"invalid archive".to_vec().into_response()
                } else {
                    state.archive.clone().into_response()
                }
            }
            "/submit" => {
                let payload: Value =
                    serde_json::from_slice(&to_bytes(req.into_body(), 4096).await.unwrap())
                        .unwrap();
                assert_eq!(payload["previewDigest"], state.preview()["previewDigest"]);
                assert!(key.starts_with(state.last_key.trim_end_matches("-create")));
                assert!(key.ends_with("-submit-preview-3"));
                state.submits += 1;
                state.draft["status"] = json!("submitted");
                if state.phase == "lost-submit" {
                    return failure(StatusCode::BAD_GATEWAY, "submit_response_lost");
                }
                success(state.draft.clone())
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        };
    }
    StatusCode::NOT_FOUND.into_response()
}
