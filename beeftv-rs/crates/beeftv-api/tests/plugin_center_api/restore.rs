use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf};

async fn records(db: &Database) -> Vec<Value> {
    let raw = repo::get_system_setting(db.pool(), repo_plugins::REGISTRY)
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}
fn find<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter().find(|r| r["id"] == id).unwrap()
}
fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for file in fs::read_dir(source).unwrap() {
        let file = file.unwrap();
        let dest = target.join(file.file_name());
        if file.file_type().unwrap().is_dir() {
            copy_tree(&file.path(), &dest);
        } else {
            fs::copy(file.path(), dest).unwrap();
        }
    }
}
fn restore_path(original: &Path, full: bool) -> PathBuf {
    let dest = std::env::temp_dir().join(format!("beeftv-plugin-restore-{}", Uuid::new_v4()));
    fs::create_dir_all(&dest).unwrap();
    fs::copy(
        DbConfig::from_data_dir(original).db_path(),
        DbConfig::from_data_dir(&dest).db_path(),
    )
    .unwrap();
    if original.join("plugin-packages").is_dir() {
        copy_tree(
            &original.join("plugin-packages"),
            &dest.join("plugin-packages"),
        );
    }
    if full {
        copy_tree(&original.join("plugins"), &dest.join("plugins"));
    }
    dest
}
async fn reopen(root: &Path) -> Database {
    let db = Database::open(&DbConfig::from_data_dir(root))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    db
}

const CLIENT: &str = "export function activate(host){return ()=>{};}";
const SKILL: &str = "---\nname: test\ndescription: fixture\n---\nhello";
const FILES: &[(&str, &str)] = &[
    ("client/index.js", CLIENT),
    ("client/page.css", "body{}"),
    ("skills/test/SKILL.md", SKILL),
];

async fn source() -> (PathBuf, String, Vec<Value>) {
    let db = new_db().await;
    let (router, _) = app(&db, "").await;
    let token = register(&router, "backupadmin").await;
    let tgz = tgz(
        json!({"name":"app-tgz","version":"1.0.1","pi":{"skills":["./skills"]},
        "beeftv":{"name":"web","client":"./client/index.js"}}),
        FILES,
    );
    let zip = zip(
        json!({"apiVersion":"beeftv.plugin/v2","id":"app-zip","name":"zip",
        "version":"1.0.0","client":"./client/index.js","contributes":{"skills":["skills"]}}),
        FILES,
    );
    for (file, bytes) in [("app.tgz", tgz), ("app.beeftv-plugin", zip)] {
        let (status, v) = upload(&router, &token, &bytes, file).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
    let (code, v) = request(
        &router,
        Method::POST,
        "/api/plugins/app-zip/disable",
        &token,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let original = records(&db).await;
    drop(router);
    db.pool().close().await;
    (db.data_dir().to_owned(), token, original)
}

async fn client(router: &Router, token: &str, id: &str) -> (StatusCode, Vec<u8>) {
    let (status, _, data) = raw(
        router,
        Request::get(format!("/api/plugins/{id}/files/client/index.js"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    (status, data)
}

#[tokio::test]
async fn restores_moved_sqlite_and_packages_from_archives_or_complete_directory() {
    let (original, token, old) = source().await;
    let full = restore_path(&original, true);
    let archives = restore_path(&original, false);
    let original_file =
        Path::new(find(&old, "app-tgz")["packageDir"].as_str().unwrap()).join("client/index.js");
    fs::write(&original_file, "old workspace should never be read").unwrap();
    for root in [full, archives] {
        let db = reopen(&root).await;
        let (router, registry) = app(&db, "").await;
        let now = records(&db).await;
        for id in ["app-tgz", "app-zip"] {
            let record = find(&now, id);
            let digest = find(&old, id)["packageSha256"].as_str().unwrap();
            let dir = root
                .join("plugins")
                .join(id)
                .join(digest)
                .canonicalize()
                .unwrap();
            assert_eq!(record["packageDir"], dir.to_str().unwrap());
            assert_eq!(record["skillDirs"][0], dir.join("skills").to_str().unwrap());
            assert_eq!(record["packageSha256"], digest);
            assert_eq!(record["installedAt"], find(&old, id)["installedAt"]);
            assert_eq!(
                fs::read_to_string(dir.join("client/index.js")).unwrap(),
                CLIENT
            );
        }
        assert_eq!(registry.skill_packages().len(), 1);
        assert_eq!(registry.skill_packages()[0].id, "app-tgz");
        assert!(
            registry.skill_packages()[0].skill_dirs[0].starts_with(root.canonicalize().unwrap())
        );
        assert_eq!(
            client(&router, &token, "app-tgz").await,
            (StatusCode::OK, CLIENT.as_bytes().to_vec())
        );
        assert_eq!(
            client(&router, &token, "app-zip").await.0,
            StatusCode::FORBIDDEN
        );
        let (status, v) = request(
            &router,
            Method::POST,
            "/api/plugins/app-zip/enable",
            &token,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            client(&router, &token, "app-zip").await.1,
            CLIENT.as_bytes()
        );
    }
    assert_eq!(
        fs::read_to_string(original_file).unwrap(),
        "old workspace should never be read"
    );
}

#[tokio::test]
async fn refuses_changed_extracted_file_and_bad_archive_without_overwriting() {
    let (original, token, rows) = source().await;
    let root = restore_path(&original, true);
    let corrupt = root
        .join("plugins/app-tgz")
        .join(find(&rows, "app-tgz")["packageSha256"].as_str().unwrap())
        .join("client/index.js");
    fs::write(&corrupt, "tampered").unwrap();
    let bad_blob = root
        .join("plugin-packages")
        .join(find(&rows, "app-zip")["packagePath"].as_str().unwrap());
    fs::write(&bad_blob, b"not the registered archive").unwrap();
    let db = reopen(&root).await;
    let (router, reg) = app(&db, "").await;
    assert!(reg.skill_packages().is_empty());
    for id in ["app-tgz", "app-zip"] {
        assert_eq!(client(&router, &token, id).await.0, StatusCode::FORBIDDEN);
        let (code, _) = request(
            &router,
            Method::POST,
            &format!("/api/plugins/{id}/enable"),
            &token,
            None,
        )
        .await;
        assert!(!code.is_success());
        let rows = records(&db).await;
        assert!(!find(&rows, id)["loadError"].as_str().unwrap().is_empty());
    }
    assert_eq!(fs::read_to_string(corrupt).unwrap(), "tampered");
    assert_eq!(fs::read(bad_blob).unwrap(), b"not the registered archive");
}

fn go_package(path: &Path, id: &str, pkg: &str) -> String {
    let mut entries: BTreeMap<&str, String> = FILES
        .iter()
        .map(|(file, content)| (*file, content.to_string()))
        .collect();
    entries.insert("package.json",json!({"name":pkg,"version":"1.0.0","beeftv":{"id":id,"name":"Direct","client":"./client/index.js"},"pi":{"skills":["skills"]}}).to_string());
    // Go 的目录摘要包含普通隐藏文件，忽略 node_modules 与 .git。
    entries.insert(".npmignore", "tmp".into());
    let mut sha = Sha256::new();
    for (file, bytes) in entries {
        let target = path.join(file);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, &bytes).unwrap();
        sha.update(file);
        sha.update([0]);
        sha.update(bytes);
        sha.update([0]);
    }
    hex::encode(sha.finalize())
}

#[tokio::test]
async fn go_direct_and_scoped_layouts_are_rebased_and_untrusted_paths_never_grant_access() {
    let db = new_db().await;
    let mut saved = vec![];
    for (id, suffix, pkg) in [
        ("flat", "", "flat"),
        ("scoped", "/node_modules/@studio/app", "@studio/app"),
        ("bad", "/../attacker", "bad"),
    ] {
        let dir = if id == "bad" {
            db.data_dir().join("plugins/attacker")
        } else {
            db.data_dir().join(format!("plugins/{id}{suffix}"))
        };
        let hash = go_package(&dir, id, pkg);
        saved.push(json!({"id":id,"manifest":{"id":id,"name":"Direct","version":"1.0.0","enabled":true,
            "apiVersion":"beeftv.plugin/v3","client":"./client/index.js","contributes":{"skills":["skills"]}},
            "source":"package","packageSha256":hash,"packageDir":format!("/old/data/plugins/{id}{suffix}"),
            "packageSpec":"/old/source/content","skillDirs":["/old/private/skills"]}));
    }
    repo::put_system_setting(
        db.pool(),
        repo_plugins::REGISTRY,
        &json!(saved).to_string(),
        "host",
    )
    .await
    .unwrap();
    let (router, reg) = app(&db, "").await;
    let token = register(&router, "restorego").await;
    let rows = records(&db).await;
    for (id, suffix) in [("flat", ""), ("scoped", "/node_modules/@studio/app")] {
        let dir = db
            .data_dir()
            .join(format!("plugins/{id}{suffix}"))
            .canonicalize()
            .unwrap();
        assert_eq!(find(&rows, id)["packageDir"], dir.to_str().unwrap());
        assert_eq!(
            find(&rows, id)["skillDirs"][0],
            dir.join("skills").to_str().unwrap()
        );
        assert_eq!(find(&rows, id)["packageSpec"], "");
        assert_eq!(client(&router, &token, id).await.1, CLIENT.as_bytes());
    }
    assert_eq!(reg.skill_packages().len(), 2);
    assert_eq!(
        client(&router, &token, "bad").await.0,
        StatusCode::FORBIDDEN
    );
    assert!(
        find(&rows, "bad")["skillDirs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_legacy_script_does_not_carry_execution_permission_to_a_different_root() {
    let db = new_db().await;
    let root = db.data_dir().join("plugins/old-script");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("manifest.json"),
        json!({"id":"old-script","name":"script","version":"1.0.0",
        "entry":"protocol.js","kind":"image"})
        .to_string(),
    )
    .unwrap();
    fs::write(root.join("protocol.js"), "function buildSubmitRequest(){}").unwrap();
    let (router, reg) = app(&db, "").await;
    let token = register(&router, "legacyscript").await;
    assert!(reg.get("old-script").is_some());
    let (again, reg) = app(&db, "").await;
    assert!(reg.get("old-script").is_some());
    drop((router, again));
    db.pool().close().await;
    let moved = restore_path(db.data_dir(), true);
    let db = reopen(&moved).await;
    let (router, reg) = app(&db, "").await;
    assert!(reg.get("old-script").is_none());
    assert!(
        !request(
            &router,
            Method::POST,
            "/api/plugins/old-script/enable",
            &token,
            None
        )
        .await
        .0
        .is_success()
    );
}
