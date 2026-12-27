use super::*;
use beeftv_db::repo::cleanup::{self, Checked};

#[tokio::test]
async fn pieces_share_one_rate_admission_while_new_uploads_stay_limited() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let spec = json!({"fileName":"small.bin","size":2});
    let session = start(&owner, &spec, 200).await;
    let id = session["uploadId"].as_str().unwrap();
    for _ in 0..75 {
        chunk(&owner, id, 0, b"ok".to_vec(), 200).await;
    }
    control(&owner, "POST", &format!("/uploads/{id}/complete"), 200).await;
    for _ in 1..60 {
        start(&owner, &spec, 200).await;
    }
    start(&owner, &spec, 429).await;
    db.pool().close().await;
}

async fn asset(db: &Database, id: &str, resource: &str) {
    let payload = json!({"data":{"storageKey":format!("resource:{resource}")}});
    repo::upsert_asset(
        db.pool(),
        OWNER,
        id,
        "image".into(),
        "material".into(),
        "archived".into(),
        "shot".into(),
        String::new(),
        String::new(),
        payload.to_string(),
    )
    .await
    .unwrap();
}

async fn remove(app: &Router, name: &str, expected: u16) {
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/api/assets/{name}?expectedStatus=archived"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let data: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(status.as_u16(), expected, "{data}");
    assert_eq!(data["code"] == 0, expected == 200);
}

async fn new_file(db: &Database, app: &Router, key: &str) -> (String, PathBuf) {
    let saved = upload(app, "", key, b"files", false, 200).await;
    let id = saved["id"].as_str().unwrap();
    let row = repo::get_resource(db.pool(), OWNER, id)
        .await
        .unwrap()
        .unwrap();
    (
        id.to_string(),
        db.data_dir().join("resources").join(row.object_key),
    )
}

#[tokio::test]
async fn only_the_last_unreferenced_copy_releases_the_file_and_space() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let (id, path) = new_file(&db, &owner, "shared").await;
    asset(&db, "first", &id).await;
    asset(&db, "second", &id).await;
    remove(&app(&db, OTHER), "first", 404).await;
    remove(&owner, "first", 200).await;
    assert_eq!(fs::read(&path).unwrap(), b"files");
    assert_eq!(
        control(&owner, "GET", "/storage-usage", 200).await["usage"]["usedBytes"],
        5
    );
    remove(&owner, "second", 200).await;
    assert!(!path.exists());
    control(&owner, "GET", &format!("/{id}"), 404).await;
    assert_eq!(
        control(&owner, "GET", "/storage-usage", 200).await["usage"]["usedBytes"],
        0
    );
    db.pool().close().await;
}

#[tokio::test]
async fn versions_are_removed_but_history_and_physical_aliases_retain_their_files() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let (id, path) = new_file(&db, &owner, "primary").await;
    let (other, second) = new_file(&db, &owner, "variant").await;
    asset(&db, "master", &id).await;
    sqlx::raw_sql("INSERT INTO asset_versions(id,asset_id,version,status,definition_json,created_at,updated_at) VALUES('v','master',1,'confirmed','{}',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
        INSERT INTO canvas_snapshots(id,canvas_id,user_id,created_at) VALUES('snap','canvas','media-owner',CURRENT_TIMESTAMP);")
        .execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO asset_representations(id,asset_version_id,resource_id,media_type,role,created_at)
        VALUES('r','v',?,'image','preview',CURRENT_TIMESTAMP)").bind(&other).execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO canvas_snapshot_resources VALUES('snap',?)")
        .bind(&id)
        .execute(db.pool())
        .await
        .unwrap();
    remove(&owner, "master", 200).await;
    assert!(!second.exists());
    assert!(path.exists());
    for table in ["asset_versions", "asset_representations"] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(n, 0);
    }
    control(&owner, "DELETE", &format!("/{id}"), 409).await;
    sqlx::query("DELETE FROM canvas_snapshot_resources")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO resources(id,user_id,kind,provider,status,size,object_key,created_at,updated_at)
        SELECT 'alias',user_id,kind,provider,status,size,object_key,created_at,updated_at FROM resources WHERE id=?")
        .bind(&id).execute(db.pool()).await.unwrap();
    control(&owner, "DELETE", &format!("/{id}"), 200).await;
    assert_eq!(fs::read(&path).unwrap(), b"files");
    control(&owner, "DELETE", "/alias", 200).await;
    assert!(!path.exists());
    db.pool().close().await;
}

#[tokio::test]
async fn failed_delete_is_durable_but_a_later_edit_invalidates_a_queued_request() {
    let dir = Temp::new();
    let db = dir.open().await;
    let owner = app(&db, OWNER);
    let (id, path) = new_file(&db, &owner, "recover").await;
    asset(&db, "blocked", &id).await;
    let saved = path.with_extension("held");
    fs::rename(&path, &saved).unwrap();
    fs::create_dir(&path).unwrap();
    remove(&owner, "blocked", 409).await;
    assert!(
        repo::get_asset(db.pool(), OWNER, "blocked")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo::get_resource(db.pool(), OWNER, &id)
            .await
            .unwrap()
            .is_some()
    );
    fs::remove_dir(&path).unwrap();
    fs::rename(&saved, &path).unwrap();
    db.pool().close().await;
    let db = dir.open().await;
    sqlx::query("UPDATE rs_resource_cleanup SET due=0 WHERE kind='asset'")
        .execute(db.pool())
        .await
        .unwrap();
    let pending = cleanup::due(db.pool(), OWNER).await.unwrap();
    assert_eq!(pending.len(), 1);
    sqlx::query("UPDATE assets SET title='edited' WHERE id='blocked'")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(matches!(
        cleanup::prepare(db.pool(), OWNER, &pending[0])
            .await
            .unwrap(),
        Checked::Changed
    ));
    assert!(cleanup::due(db.pool(), OWNER).await.unwrap().is_empty());
    assert!(path.exists());
    remove(&app(&db, OWNER), "blocked", 200).await;
    assert!(!path.exists());
    db.pool().close().await;
}
