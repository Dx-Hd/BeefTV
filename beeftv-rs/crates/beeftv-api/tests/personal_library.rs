#[allow(dead_code)]
mod support;
use axum::{Router, http::Method};
use beeftv_db::{Database, repo, repo_prompts, repo_user_data};
use serde_json::{Value, json};
use support::{account_app, register, request};

async fn send(
    app: &Router,
    who: &str,
    method: Method,
    path: &str,
    body: Value,
    expect: u16,
) -> Value {
    let (status, v) = request(app, method, path, who, (!body.is_null()).then_some(body)).await;
    assert_eq!(status.as_u16(), expect, "{path} {}", v["msg"]);
    assert_eq!(v["code"] == 0, expect == 200);
    v["data"].clone()
}

async fn get(app: &Router, who: &str, path: &str) -> Value {
    send(app, who, Method::GET, path, Value::Null, 200).await
}

#[tokio::test]
async fn profile_identity_favorites_use_and_revision_belong_to_the_signed_in_workspace() {
    let (app, a) = account_app().await;
    let b = register(&app, "style2").await;
    let mut doc = json!({"schemaVersion":1,"revision":88,"presetId":"original","source":"builtin","title":" 早春 ","prompt":"手绘水彩",
    "selection":{"medium":"宣纸"},"tags":[" 墨 ",""],"assets":[{"id":"mod","provider":"user","title":"画幅","kind":"prompt","status":"validated","promptFragment":"横向构图","license":{"commercial":false,"note":"保留署名"}}]});
    let url = "/api/style-profiles";
    let created = send(
        &app,
        &a,
        Method::POST,
        url,
        json!({"profileJson":doc.to_string()}),
        200,
    )
    .await;
    let p = &created["profile"];
    let id = p["id"].as_str().unwrap();
    let saved: Value = serde_json::from_str(p["profileJson"].as_str().unwrap()).unwrap();
    assert_ne!(id, "original");
    assert_eq!(p["revision"], 1);
    assert_eq!(saved["presetId"], id);
    assert_eq!(saved["sourceProfileId"], id);
    assert_eq!(saved["assets"][0]["license"]["note"], "保留署名");
    assert_eq!(saved["selection"]["medium"], "宣纸");
    assert_eq!(saved["tags"], json!(["墨"]));
    let path = format!("{url}/{id}");
    let fav = format!("{path}/favorite");
    let used = format!("{path}/use");
    send(&app, &a, Method::PATCH, &fav, json!({"favorite":true}), 200).await;
    send(&app, &a, Method::POST, &used, Value::Null, 200).await;
    doc["title"] = json!("暮春");
    send(
        &app,
        &a,
        Method::PATCH,
        &path,
        json!({"profileJson":doc.to_string(),"expectedRevision":1}),
        200,
    )
    .await;
    send(
        &app,
        &a,
        Method::PATCH,
        &path,
        json!({"profileJson":doc.to_string(),"expectedRevision":1}),
        409,
    )
    .await;
    send(
        &app,
        &b,
        Method::PATCH,
        &path,
        json!({"profileJson":doc.to_string()}),
        404,
    )
    .await;
    send(
        &app,
        &b,
        Method::PATCH,
        &fav,
        json!({"favorite":false}),
        404,
    )
    .await;
    send(&app, &b, Method::POST, &used, Value::Null, 404).await;
    send(&app, &b, Method::DELETE, &path, Value::Null, 404).await;
    let current = get(&app, &a, url).await;
    let stored = &current["profiles"][0];
    assert_eq!(stored["name"], "暮春");
    assert_eq!(stored["revision"], 2);
    assert_eq!(stored["favorite"], true);
    assert!(stored["lastUsedAt"].is_string());
    doc["assets"][0]["referenceResourceIds"] = json!(["missing"]);
    send(
        &app,
        &a,
        Method::POST,
        url,
        json!({"profileJson":doc.to_string()}),
        400,
    )
    .await;
    doc["assets"] = json!([]);
    doc["coverUrl"] = json!("javascript:alert(1)");
    send(
        &app,
        &a,
        Method::POST,
        url,
        json!({"profileJson":doc.to_string()}),
        400,
    )
    .await;
    send(
        &app,
        &a,
        Method::PATCH,
        "/api/style-presets/ink/favorite",
        json!({"favorite":true}),
        200,
    )
    .await;
    send(
        &app,
        &a,
        Method::POST,
        "/api/style-presets/ink/use",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(
        get(&app, &a, url).await["presetActivity"][0]["favorite"],
        true
    );
    assert_eq!(get(&app, &b, url).await["presetActivity"], json!([]));
    assert_eq!(get(&app, &b, url).await["profiles"], json!([]));
    send(&app, &a, Method::DELETE, &path, Value::Null, 200).await;
    assert_eq!(get(&app, &a, url).await["profiles"], json!([]));
}

#[tokio::test]
async fn prompt_preferences_allow_only_declared_variables_and_keep_private_context() {
    let (app, a) = account_app().await;
    let b = register(&app, "scribe").await;
    let root = "/api/settings/prompt-templates";
    let path = format!("{root}/chapter_assets_extract");
    let list = get(&app, &b, root).await;
    assert_eq!(list["preferences"].as_array().unwrap().len(), 9);
    let entry = &list["preferences"][0];
    let params = json!({"baseTemplateId":entry["template"]["id"],"mode":"rewrite","content":"描摹{{项目画风}}"});
    send(&app, &b, Method::PATCH, &path, params, 200).await;
    send(&app, &b, Method::PATCH, &path, json!({"hidden":true}), 200).await;
    for (value, code) in [
        (
            json!({"mode":"append","content":"不允许 {{章节正文}}"}),
            400,
        ),
        (
            json!({"mode":"rewrite","content":"abc","baseTemplateId":"old"}),
            409,
        ),
        (json!({"mode":"unknown"}), 400),
        (json!({"mode":"rewrite","content":"a".repeat(12001)}), 400),
    ] {
        send(&app, &b, Method::PATCH, &path, value, code).await;
    }
    let other = get(&app, &a, root).await;
    assert!(other["preferences"][0]["customization"].is_null());
    let mine = get(&app, &b, root).await;
    assert_eq!(
        mine["preferences"][0]["customization"]["content"],
        "描摹{{项目画风}}"
    );
    assert_eq!(mine["preferences"][0]["hidden"], true);
    send(&app, &b, Method::DELETE, &path, Value::Null, 200).await;
    let after = get(&app, &b, root).await;
    assert!(after["preferences"][0]["customization"].is_null());
    assert_eq!(after["preferences"][0]["hidden"], false);
}

#[tokio::test]
async fn canvas_limit_rejects_oversized_saves_atomically_but_zero_allows_larger_documents() {
    let (app, a) = account_app().await;
    let b = register(&app, "screen2").await;
    let limit = "/api/resources/storage-usage";
    let snapshot = "/api/user-data/snapshot";
    assert_eq!(get(&app, &a, limit).await["canvasDocumentMB"], 64);
    for mb in [json!(1.2), json!(-1), json!(513), Value::Null] {
        send(
            &app,
            &a,
            Method::PATCH,
            limit,
            json!({"canvasDocumentMB":mb}),
            400,
        )
        .await;
    }
    send(
        &app,
        &a,
        Method::PATCH,
        limit,
        json!({"canvasDocumentMB":1}),
        200,
    )
    .await;
    assert_eq!(get(&app, &b, limit).await["canvasDocumentMB"], 64);
    let doc = "/api/canvas-projects/scope";
    send(
        &app,
        &a,
        Method::PUT,
        doc,
        json!({"document":{"title":"A","nodes":[]}}),
        200,
    )
    .await;
    let large = json!({"document":{"title":"B","revision":1,"note":"测".repeat(710000)}});
    send(&app, &a, Method::PUT, doc, large.clone(), 413).await;
    send(
        &app,
        &a,
        Method::POST,
        "/api/canvas/projects",
        json!({"title":"bad","payloadJson":large.to_string()}),
        413,
    )
    .await;
    send(
        &app,
        &a,
        Method::PUT,
        "/api/assets/asset-a",
        json!({"title":"风景","kind":"image","data":{"width":32,"height":48}}),
        200,
    )
    .await;
    let backup = get(&app, &a, snapshot).await;
    assert_eq!(backup["projects"][0]["title"], "A");
    assert_eq!(backup["projects"][0]["revision"], 1);
    assert_eq!(backup["assets"][0]["title"], "风景");
    assert_eq!(
        get(&app, &b, snapshot).await,
        json!({"assets":[],"projects":[]})
    );
    send(
        &app,
        &a,
        Method::PATCH,
        limit,
        json!({"canvasDocumentMB":0}),
        200,
    )
    .await;
    let r = send(&app, &a, Method::PUT, doc, large, 200).await;
    assert_eq!(r["project"]["revision"], 2);
    assert_eq!(r["project"]["note"].as_str().unwrap().len(), 2_130_000);
}

#[tokio::test]
async fn file_usage_counts_ready_objects_once_and_snapshot_is_not_truncated() {
    let db = Database::open_in_memory().await.unwrap();
    db.ensure_core_tables().await.unwrap();
    let pool = db.pool();
    let owner = repo::ensure_default_workspace(pool).await.unwrap().id;
    for (id, provider, key, size, status, user) in [
        ("a", "local", "p", 10, "ready", owner.as_str()),
        ("b", "", "p", 20, "ready", owner.as_str()),
        ("c", "r2", "p", 30, "ready", owner.as_str()),
        ("d", "local", "q", 50, "failed", owner.as_str()),
        ("e", "local", "q", 100, "ready", "other"),
    ] {
        sqlx::query("INSERT INTO resources (id,user_id,provider,object_key,size,status,created_at,updated_at) VALUES (?,?,?,?,?,?,'2026','2026')")
            .bind(id).bind(user).bind(provider).bind(key).bind(size).bind(status).execute(pool).await.unwrap();
    }
    repo::put_system_setting(
        pool,
        "runtime_policy",
        r#"{"resource":{"storedFileGB":8}}"#,
        &owner,
    )
    .await
    .unwrap();
    assert_eq!(
        repo_user_data::usage(pool, &owner, true).await.unwrap(),
        (50, 8 << 30, 64)
    );
    sqlx::query(
        "WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<505)
        INSERT INTO canvas_projects (id,user_id,title,payload_json,revision,created_at,updated_at)
        SELECT CAST(i AS TEXT),?,'{}','{}',1,'2026','2026' FROM seq",
    )
    .bind(&owner)
    .execute(pool)
    .await
    .unwrap();
    let result = repo_user_data::snapshot(pool, &owner).await.unwrap();
    assert_eq!(result.1.len(), 505);
    let op = "skill_draft";
    repo_prompts::save(
        pool,
        &owner,
        op,
        serde_json::from_value(json!({"mode":"rewrite","content":"请只输出简表"})).unwrap(),
    )
    .await
    .unwrap();
    let t=repo::create_task(pool,&owner,repo::CreateTaskInput{
        project_id:String::new(),client_operation_id:None,task_type:"canvas_text".into(),prompt:"placeholder".into(),
        operation:"generate".into(),provider:"studio".into(), model:"demo".into(),
        input_json:json!({"metadata":{"promptTemplateOperation":op,"promptTemplateVariables":{"用户想法":"夏天的蝉鸣"}}}).to_string()
    }).await.unwrap();
    assert!(
        t.prompt.starts_with("请只输出简表")
            && t.prompt.contains("夏天的蝉鸣")
            && t.prompt.contains("skill-draft/v1")
    );
    sqlx::query("INSERT INTO prompt_templates(id,operation,version,content,enabled,output_type) VALUES('new',?,2,'v2',1,'json')")
        .bind(op).execute(pool).await.unwrap();
    let prefs = repo_prompts::list(pool, &owner).await.unwrap();
    assert!(
        prefs["preferences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["definition"]["operation"] == op && p["outdated"] == true)
    );
}
