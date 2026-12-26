use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use beeftv_agent::AgentRuntime;
use beeftv_api::{
    AppState, build_router,
    security::{RateLimiter, SecurityConfig},
};
use beeftv_db::{
    Database, DbConfig,
    repo_skill_context::{Pin, package, publication},
    repo_skills,
};
use beeftv_media::storage::LocalResourceStore;
use beeftv_ops::WorkspaceOps;
use beeftv_providers::plugin_runtime::{PluginCatalog, PluginRegistry, PluginSkillPackage};
use beeftv_tasks::{text_replay::TextReplayHub, worker::spawn_task_worker};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
};
use tower::ServiceExt;
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

const OWNER: &str = "writer";

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        for _ in 0..10 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
}
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("skill-library-{}", Uuid::new_v4())))
    }
    async fn open(&self) -> Database {
        let db = Database::open(&DbConfig::from_data_dir(&self.0))
            .await
            .unwrap();
        db.ensure_core_tables().await.unwrap();
        db
    }
}

fn state(db: &Database, user: &str) -> AppState {
    let text_replay = TextReplayHub::new();
    let storage = LocalResourceStore::from_data_dir(db.data_dir());
    let plugin_registry = PluginRegistry::with_builtins();
    let worker = spawn_task_worker(
        db.clone(),
        text_replay.clone(),
        storage.clone(),
        plugin_registry.clone(),
        1,
    );
    worker.shutdown();
    let agent = AgentRuntime::new(WorkspaceOps::new(db.clone(), user.into(), None));
    AppState {
        db: db.clone(),
        workspace_id: user.into(),
        text_replay,
        storage,
        plugin_registry,
        worker,
        agent,
        security: SecurityConfig::default(),
        rate_limiter: RateLimiter::new(),
    }
}

async fn raw(
    app: &Router,
    method: &str,
    route: &str,
    media: &str,
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let request = Request::builder()
        .uri(format!("/api/skills{route}"))
        .method(method)
        .header(header::CONTENT_TYPE, media)
        .body(Body::from(body))
        .unwrap();
    let res = app.clone().oneshot(request).await.unwrap();
    let (head, body) = res.into_parts();
    let bytes = to_bytes(body, 4 << 20).await.unwrap();
    (head.status, head.headers, bytes.to_vec())
}
async fn call(app: &Router, method: &str, route: &str, data: Value, success: bool) -> Value {
    let (status, _, bytes) = raw(
        app,
        method,
        route,
        "application/json",
        data.to_string().into_bytes(),
    )
    .await;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        panic!(
            "{method} {route} {status} {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    assert_eq!(
        status.is_success(),
        success,
        "{method} {route} {status} {body}"
    );
    assert_eq!(
        body["code"] == 0,
        success,
        "{method} {route} {status} {body}"
    );
    if success { body["data"].clone() } else { body }
}
async fn get(app: &Router, route: &str) -> Value {
    call(app, "GET", route, Value::Null, true).await
}
async fn set(app: &Router, method: &str, route: &str) -> Value {
    call(app, method, route, Value::Null, true).await["skill"].clone()
}
fn payload(name: &str, content: &str, private: bool) -> Value {
    json!({"skillName":name,"description":"内容检查","instruction":content,"isPrivate":private,"tag":"drama",
       "showcaseMedia":[{"type":"image","showcaseUrl":"https://example.org/s.png","showcaseUri":"s"}],"extraInfo":"电影"})
}
fn path(skill: &Value) -> String {
    format!("/{}", skill["skillId"].as_str().unwrap())
}

fn zip(files: &[(&str, &[u8])], comment: &str) -> Vec<u8> {
    let mut data = ZipWriter::new(Cursor::new(Vec::new()));
    if !comment.is_empty() {
        data.set_comment(comment.to_owned())
    }
    for (path, value) in files {
        data.start_file(*path, SimpleFileOptions::default())
            .unwrap();
        data.write_all(value).unwrap();
    }
    data.finish().unwrap().into_inner()
}
async fn upload(
    app: &Router,
    name: &str,
    bytes: &[u8],
    fields: &[(&str, &str)],
    success: bool,
) -> Value {
    let mut body = format!(
        "--upload\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n"
    )
    .into_bytes();
    body.extend(bytes);
    for (key, value) in fields {
        body.extend(
            format!(
                "\r\n--upload\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}"
            )
            .as_bytes(),
        );
    }
    body.extend(b"\r\n--upload--\r\n");
    let (status, _, bytes) = raw(
        app,
        "POST",
        "/install",
        "multipart/form-data; boundary=upload",
        body,
    )
    .await;
    let res: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status.is_success(), success, "{status} {res}");
    assert_eq!(res["code"] == 0, success);
    res["data"]["skill"].clone()
}

#[tokio::test]
async fn state_persists_independently_and_private_writes_never_cross_accounts() {
    let dir = Temp::new();
    let db = dir.open().await;
    let app = build_router(state(&db, OWNER));
    let other = build_router(state(&db, "reader"));
    let skill =
        call(&app, "POST", "", payload("同名", "私人脚本", true), true).await["skill"].clone();
    let pin = Pin::parse(&skill).unwrap();
    let key = path(&skill);
    assert_eq!(skill["isAdded"], true);
    assert_eq!(skill["showcaseMedia"][0]["showcaseUri"], "s");
    assert_eq!(skill["sourceType"], "markdown");
    assert_eq!(get(&app, "").await["totalCount"], 0);
    for suffix in [
        "",
        "/files",
        "/file?path=SKILL.md",
        "/file/raw?path=SKILL.md",
        "/bundle",
        "/search?q=abc",
    ] {
        let err = call(&other, "GET", &format!("{key}{suffix}"), Value::Null, false).await;
        assert!(!err.to_string().contains("私人脚本"));
    }
    for (method, suffix) in [
        ("PUT", ""),
        ("DELETE", ""),
        ("POST", "/add"),
        ("POST", "/like"),
    ] {
        call(
            &other,
            method,
            &format!("{key}{suffix}"),
            payload("越权", "修改", false),
            false,
        )
        .await;
    }
    let like = format!("{key}/like");
    let add = format!("{key}/add");
    let (liked, disabled) = tokio::join!(set(&app, "POST", &like), set(&app, "DELETE", &add));
    assert_eq!(liked["isLike"], true);
    assert_eq!(disabled["isAdded"], false);
    assert_eq!(get(&app, "/added").await["skills"], json!([]));
    {
        let mut c = db.pool().acquire().await.unwrap();
        assert!(
            package::resolve(&mut c, db.data_dir(), OWNER, &pin, "", false)
                .await
                .is_err()
        );
    }
    drop((app, other));
    db.pool().close().await;
    let db = dir.open().await;
    let app = build_router(state(&db, OWNER));
    let back = get(&app, "?scope=favorites&tag=drama").await;
    assert_eq!(back["skills"][0]["versionId"], pin.version_id);
    assert_eq!(back["skills"][0]["isAdded"], false);
    assert_eq!(back["skills"][0]["likeCount"], 1);
    assert_eq!(get(&app, "?scope=mine").await["totalCount"], 1);
    assert_eq!(
        get(&app, "?scope=created&search=nomatch").await["totalCount"],
        0
    );
    assert_eq!(set(&app, "POST", &add).await["isLike"], true);
    assert_eq!(set(&app, "DELETE", &like).await["isAdded"], true);
    let another =
        call(&app, "POST", "", payload("同名", "公开指令", false), true).await["skill"].clone();
    let other = build_router(state(&db, "reader"));
    let public = path(&another);
    assert_ne!(public, key);
    assert_eq!(get(&other, &public).await["skill"]["isOwner"], false);
    call(
        &other,
        "PUT",
        &public,
        payload("越权", "不允许", false),
        false,
    )
    .await;
    call(&other, "DELETE", &public, Value::Null, false).await;
    call(
        &other,
        "GET",
        &format!("/market/versions{public}"),
        Value::Null,
        false,
    )
    .await;
    let shared = set(&other, "POST", &format!("{public}/add")).await;
    assert_eq!(shared["addedCount"], 2);
    assert_eq!(
        get(&other, "/added").await["skills"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let list = get(&app, "?scope=mine&pageSize=1&sort=popular").await;
    assert_eq!(list["skills"][0]["skillId"], another["skillId"]);
    assert!(list["skills"][0].get("instruction").is_none());
    assert_eq!(list["nextOffset"], 1);
    assert_eq!(list["hasMore"], true);
    assert_eq!(
        get(&app, "?scope=mine&page=2&pageSize=1").await["nextOffset"],
        0
    );
    assert_eq!(
        call(&app, "DELETE", &key, Value::Null, true).await["deleted"],
        true
    );
    assert!(package::archive_path(&dir.0, &pin.skill_id, &pin.version_id, false).is_err());
    assert_eq!(get(&app, &public).await["skill"]["instruction"], "公开指令");
    db.pool().close().await;
}

#[tokio::test]
async fn import_preview_search_binary_export_and_archive_rejection() {
    let dir = Temp::new();
    let db = dir.open().await;
    let app = build_router(state(&db, OWNER));
    let md = "---\nname: old-key\ndescription: >-\n  first\n  line\nmetadata:\n  version: '2.3'\n---\n# 摄影技巧\n\nShoot.";
    let image = vec![0xfa; 52 * 1024 + 5];
    let data = zip(
        &[
            ("wrapper/my/SKILL.md", md.as_bytes()),
            ("wrapper/my/assets/sample.png", &image),
            (
                "wrapper/my/references/note.txt",
                "附注\nMATCH one\nmatch two".as_bytes(),
            ),
            ("wrapper/my/scripts/helper.js", b"console.log('ok')"),
        ],
        "",
    );
    let skill = upload(
        &app,
        "sample.zip",
        &data,
        &[("tag", "drama"), ("isPrivate", "true")],
        true,
    )
    .await;
    let key = path(&skill);
    assert_eq!(skill["skillName"], "摄影技巧");
    assert_eq!(skill["version"], "2.3");
    assert_eq!(skill["description"], "first line");
    assert_eq!(skill["sourceType"], "zip");
    assert_eq!(skill["isPrivate"], true);
    assert_eq!(skill["fileCount"], 4);
    let files = get(&app, &format!("{key}/files")).await;
    assert_eq!(files["files"][0]["kind"], "markdown");
    assert_eq!(files["files"][3]["kind"], "code");
    assert_eq!(files["files"][3]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        get(&app, &format!("{key}/file?path=SKILL.md")).await["file"]["content"],
        md
    );
    assert_eq!(
        get(&app, &format!("{key}/file?path=assets%2Fsample.png")).await["file"]["binary"],
        true
    );
    let result = get(&app, &format!("{key}/search?q=Match")).await;
    assert_eq!(
        result["results"][0],
        json!({"line":2,"path":"references/note.txt","snippet":"MATCH one"})
    );
    assert_eq!(result["results"].as_array().unwrap().len(), 2);
    let (status, headers, body) = raw(
        &app,
        "GET",
        &format!("{key}/file/raw?path=assets%2Fsample.png"),
        "",
        vec![],
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(body, image);
    let bundle = get(&app, &format!("{key}/bundle")).await;
    assert_eq!(bundle["bundle"]["contentHash"], skill["contentHash"]);
    assert_eq!(
        BASE64
            .decode(
                bundle["bundle"]["files"][1]["contentBase64"]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
        image
    );
    let mut metadata = payload("同名", "禁止替换归档入口", true);
    metadata["instruction"] = json!("");
    let edited = call(&app, "PUT", &key, metadata, true).await;
    assert_eq!(edited["skill"]["versionId"], skill["versionId"]);
    assert_eq!(edited["skill"]["instruction"], md);
    call(
        &app,
        "GET",
        &format!("{key}/file?path=..%2Fsecret"),
        Value::Null,
        false,
    )
    .await;
    for invalid in [
        "../secret",
        "a/../../secret",
        "C:/tmp",
        "skill.md",
        "nested\\.bash",
        ".env",
    ] {
        let bad = zip(
            &[("SKILL.md", md.as_bytes()), (invalid, b"not included")],
            "",
        );
        upload(&app, "unsafe.zip", &bad, &[], false).await;
    }
    let duplicate = zip(
        &[
            ("SKILL.md", md.as_bytes()),
            ("aaa.txt", b"one"),
            ("bbb.txt", b"two"),
        ],
        "",
    );
    let mut duplicate = duplicate;
    while let Some(n) = duplicate.windows(7).position(|w| w == b"bbb.txt") {
        duplicate[n..n + 7].copy_from_slice(b"aaa.txt");
    }
    upload(&app, "duplicate.zip", &duplicate, &[], false).await;
    let ambiguous = zip(
        &[
            ("first/SKILL.md", md.as_bytes()),
            ("second/SKILL.md", md.as_bytes()),
        ],
        "",
    );
    upload(&app, "ambiguous.zip", &ambiguous, &[], false).await;
    assert_eq!(get(&app, "?scope=mine").await["totalCount"], 1);
    let pin = Pin::parse(&skill).unwrap();
    fs::write(
        package::archive_path(&dir.0, &pin.skill_id, &pin.version_id, false).unwrap(),
        b"broken",
    )
    .unwrap();
    for suffix in [
        "/bundle",
        "/files",
        "/search?q=abc",
        "/file/raw?path=SKILL.md",
    ] {
        assert_eq!(
            call(&app, "GET", &format!("{key}{suffix}"), Value::Null, false).await["reason"],
            "skill_package_changed"
        );
    }
    db.pool().close().await;
}

#[tokio::test]
async fn same_name_markdown_edits_and_rollbacks_keep_dialog_pins() {
    let dir = Temp::new();
    let db = dir.open().await;
    let app = build_router(state(&db, OWNER));
    let draft = publication::create(
        &db,
        OWNER,
        None,
        "原名",
        "私人草稿",
        repo_skills::Files::from([("SKILL.md".into(), b"Original instruction".to_vec())]),
    )
    .await
    .unwrap();
    let other = upload(
        &app,
        "mine.md",
        b"# Original\n\nContent",
        &[("name", "原名"), ("description", "自定义")],
        true,
    )
    .await;
    let key = path(&draft);
    assert_ne!(draft["skillId"], other["skillId"]);
    let edited =
        call(&app, "PUT", &key, payload("新名字", "新的指令", true), true).await["skill"].clone();
    assert_eq!(edited["skillId"], draft["skillId"]);
    assert_ne!(edited["versionId"], draft["versionId"]);
    assert_eq!(
        get(&app, &path(&other)).await["skill"]["description"],
        "自定义"
    );
    let versions = get(&app, &format!("/market/versions{key}")).await;
    assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
    assert_eq!(versions["versions"][0]["id"], edited["versionId"]);
    let request = |s: &Value| json!({"skillId":draft["skillId"],"versionId":s["versionId"]});
    call(&app, "POST", "/market/rollback", request(&other), false).await;
    assert_eq!(
        get(&app, &key).await["skill"]["versionId"],
        edited["versionId"]
    );
    let back = call(&app, "POST", "/market/rollback", request(&draft), true).await["skill"].clone();
    assert_eq!(back["versionId"], draft["versionId"]);
    assert_eq!(back["instruction"], "Original instruction");
    assert_eq!(back["skillName"], "新名字");
    let pin = Pin::parse(&edited).unwrap();
    {
        let mut conn = db.pool().acquire().await.unwrap();
        assert_eq!(
            package::resolve(&mut conn, db.data_dir(), OWNER, &pin, "", false)
                .await
                .unwrap()
                .entry,
            "新的指令"
        );
    }
    let list = package::catalog(&db, OWNER, &pin.skill_id, "", 0, 5)
        .await
        .unwrap();
    assert_eq!(list["skills"][0]["pin"]["versionId"], draft["versionId"]);
    fs::write(
        package::archive_path(&dir.0, &pin.skill_id, &pin.version_id, false).unwrap(),
        b"bad",
    )
    .unwrap();
    call(&app, "POST", "/market/rollback", request(&edited), false).await;
    assert_eq!(
        get(&app, &key).await["skill"]["versionId"],
        draft["versionId"]
    );
    call(&app, "POST", &format!("{key}/sync"), Value::Null, false).await;
    for url in [
        "https://user:secret@github.com/a/b",
        "https://github.com.evil.invalid/a/b",
        "http://localhost/test/project",
        "https://github.com/a/b?token=demo",
        "https://github.com/a/b/blob/main/file",
    ] {
        call(&app, "POST", "/install/github", json!({"url":url}), false).await;
    }
    db.pool().close().await;
}

#[tokio::test]
async fn plugin_directory_upgrade_disablement_and_slug_collisions_are_scoped() {
    let dir = Temp::new();
    let db = dir.open().await;
    let root = dir.0.join("skills");
    let child = root.join("example");
    fs::create_dir_all(&child).unwrap();
    let entry = child.join("SKILL.md");
    fs::write(&entry, b"# Plugin skill\n\nVersion 1.").unwrap();
    let set_plugins = |user: &str, enabled: bool, version: &str| {
        let state = state(&db, user);
        let mut catalog = PluginCatalog::default();
        if enabled {
            for id in ["test.tool", "test-tool"] {
                catalog.add_skills(PluginSkillPackage {
                    id: id.into(),
                    name: "示例".into(),
                    version: version.into(),
                    skill_dirs: vec![root.clone(), child.clone()],
                });
            }
        }
        state.plugin_registry.publish(catalog, dir.0.clone());
        state
    };
    let app = build_router(set_plugins(OWNER, true, "v1"));
    let list = get(&app, "/added").await;
    assert_eq!(list["skills"].as_array().unwrap().len(), 2);
    let picked = &list["skills"][0];
    let key = path(picked);
    let pin = Pin::parse(picked).unwrap();
    set(&app, "DELETE", &format!("{key}/add")).await;
    fs::write(&entry, b"# Plugin skill\n\nVersion 2.").unwrap();
    let app = build_router(set_plugins(OWNER, true, "v2"));
    let newer = get(&app, &key).await;
    assert_eq!(newer["skill"]["isAdded"], false);
    assert_eq!(newer["skill"]["version"], "v2");
    assert_ne!(newer["skill"]["versionId"], picked["versionId"]);
    assert_eq!(newer["skill"]["sourceUrl"], picked["sourceUrl"]);
    let app = build_router(set_plugins(OWNER, false, ""));
    assert_eq!(get(&app, "?scope=mine").await["totalCount"], 0);
    call(&app, "GET", &key, Value::Null, false).await;
    let app = build_router(set_plugins(OWNER, true, "v2"));
    let versions = get(&app, &format!("/market/versions{key}")).await;
    assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
    assert_eq!(get(&app, &key).await["skill"]["isAdded"], false);
    let other = build_router(set_plugins("reader", true, "v2"));
    assert_eq!(
        get(&other, "/added").await["skills"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        get(&app, "/added").await["skills"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        package::catalog(&db, OWNER, &pin.skill_id, "", 0, 5)
            .await
            .unwrap()["total"],
        0
    );
    db.pool().close().await;
}

#[path = "skills_api/github.rs"]
mod github;

#[tokio::test]
async fn plugin_runtime_refresh_filters_by_site_identity_without_affecting_other_accounts() {
    let first = Temp::new();
    let second = Temp::new();
    let db1 = first.open().await;
    let db2 = second.open().await;
    let root = first.0.join("comic");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("SKILL.md"), b"# Comic\n\nStoryboards").unwrap();
    fs::create_dir(root.join("scripts")).unwrap();
    fs::write(root.join("scripts/p.js"), b"console.log(1)").unwrap();
    let registry = PluginRegistry::with_builtins();
    let mut source = PluginCatalog::default();
    source.declare("personal", vec![], true);
    source.add_skills(PluginSkillPackage {
        id: "personal".into(),
        name: "个人插件".into(),
        version: "1".into(),
        skill_dirs: vec![root.clone()],
    });
    registry.publish(source, first.0.clone());
    let app = |db: &Database, account: &str| {
        let mut s = state(db, OWNER);
        s.plugin_registry = registry.for_user(account);
        build_router(s)
    };
    let first_app = app(&db1, "site-first");
    let other_app = app(&db2, "site-second");
    let skill = get(&first_app, "/added").await["skills"][0].clone();
    let pin = Pin::parse(&skill).unwrap();
    let other = get(&other_app, "/added").await["skills"][0].clone();
    assert_ne!(other["versionId"], skill["versionId"]);
    registry.set_blocked("site-first", "personal", true);
    assert_eq!(get(&first_app, "/added").await["skills"], json!([]));
    assert_eq!(
        get(&other_app, "/added").await["skills"][0]["versionId"],
        other["versionId"]
    );
    {
        let mut c = db1.pool().acquire().await.unwrap();
        assert!(
            package::resolve(&mut c, db1.data_dir(), OWNER, &pin, "scripts/p.js", false)
                .await
                .is_err()
        );
    }
    registry.set_blocked("site-first", "personal", false);
    assert_eq!(
        get(&first_app, "/added").await["skills"][0]["versionId"],
        skill["versionId"]
    );
    fs::write(root.join("SKILL.md"), b"").unwrap();
    assert_eq!(
        get(&first_app, "/added").await["skills"][0]["versionId"],
        skill["versionId"]
    );
    registry.publish(PluginCatalog::default(), first.0.clone());
    assert_eq!(get(&first_app, "/added").await["skills"], json!([]));
    assert_eq!(get(&other_app, "/added").await["skills"], json!([]));
    db1.pool().close().await;
    db2.pool().close().await;
}
