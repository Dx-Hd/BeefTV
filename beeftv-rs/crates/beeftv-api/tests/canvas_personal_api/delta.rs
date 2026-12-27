use super::*;

#[tokio::test]
async fn stale_delete_preserves_current_document_drawings_and_snapshots() {
    let f = Fixture::new().await;
    let id = "guarded";
    f.canvas(id, json!({"title":"A","nodes":[]})).await;
    f.api(Method::POST, "/canvas-projects/guarded/history", json!({}))
        .await;
    let path = "/canvas-projects/guarded/drawings/d1";
    f.api(
        Method::PUT,
        path,
        json!({"drawing":{"drawingId":"d1", "revision":0, "engine":"excalidraw",
        "pageCount":1,"shapeCount":1,"snapshot":{"elements":[{"type":"line","id":"shape"}]}}}),
    )
    .await;
    let updated = f
        .canvas(id, json!({"title":"B", "revision":1, "nodes":[]}))
        .await;
    assert_eq!(updated["revision"], 2);
    let history = f.history(id).await;
    assert!(!history["snapshots"].as_array().unwrap().is_empty());
    for base in ["/canvas-projects", "/canvas/projects"] {
        let (status, body) = f
            .call(
                Method::DELETE,
                &format!("{base}/guarded?expectedRevision=1"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["reason"], "stale_revision");
    }
    assert_eq!(f.history(id).await, history);
    assert_eq!(
        f.api(Method::GET, path, Value::Null).await["drawing"]["revision"],
        1
    );
    assert_eq!(
        f.api(Method::GET, "/canvas-projects/guarded", Value::Null)
            .await["project"],
        updated
    );
    f.api(
        Method::DELETE,
        "/canvas-projects/guarded?expectedRevision=2",
        Value::Null,
    )
    .await;
    assert_eq!(
        f.call(Method::GET, "/canvas-projects/guarded", Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn workspace_group_never_becomes_a_domain_project_or_loses_siblings() {
    let f = Fixture::new().await;
    for (id, name) in [("root-a", "first"), ("chapter-b", "second")] {
        let doc = json!({"workspaceProjectId":"root-a","title":"lake","canvasTitle":name,"nodes":[{"id":"a"}]});
        let saved = f.canvas(id, doc).await;
        assert!(saved["projectId"].is_null());
        assert_eq!(saved["workspaceProjectId"], "root-a");
    }
    f.api(
        Method::PATCH,
        "/canvas-projects/chapter-b",
        json!({"opId":"sibling-edit","expectedRevision":1,
        "delta":{"nodes":{"upsert":[{"id":"a","title":"new"}]}}}),
    )
    .await;
    let child = f
        .api(Method::GET, "/canvas-projects/chapter-b", Value::Null)
        .await;
    assert_eq!(child["project"]["workspaceProjectId"], "root-a");
    let page = f
        .api(
            Method::GET,
            "/canvas-projects?projectId=independent&groupBy=workspace&q=second&page=1",
            Value::Null,
        )
        .await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["projects"][0]["id"], "root-a");
    assert_eq!(page["projects"][0]["canvasCount"], 2);
    let siblings = f
        .api(
            Method::GET,
            "/canvas-projects?workspaceProjectId=root-a&page=1",
            Value::Null,
        )
        .await;
    assert_eq!(siblings["total"], 2);
    assert_eq!(siblings["projects"][1]["canvasTitle"], "second");
    let (status, _) = f
        .call(
            Method::PUT,
            "/canvas-projects/no-project",
            json!({"project":{"projectId":"missing","workspaceProjectId":"root-a","nodes":[]}}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let linked = f
        .api(
            Method::GET,
            &format!("/canvas-projects?page=1&projectId={}", f.project),
            Value::Null,
        )
        .await;
    assert_eq!(linked["total"], 0);
}

#[tokio::test]
async fn delta_replays_once_reorders_without_position_changes_and_restores() {
    let f = Fixture::new().await;
    let doc = json!({"title":"Initial","nodes":[{"id":"one","title":"A"},{"id":"two","title":"B"}],
        "connections":[{"id":"wire","fromNodeId":"one","toNodeId":"two"}],"untouched":{"marker":"old"},"canvasTitle":"remove"});
    f.canvas("edits", doc.clone()).await;
    let key = "/canvas-projects/edits";
    let patch = json!({"opId":"delta-proof","expectedRevision":1,"delta":{
        "nodes":{"remove":["two"],"upsert":[{"id":"three","title":"C"}],"order":["three","one"]},
        "connections":{"remove":["wire"],"upsert":[{"id":"new","fromNodeId":"one","toNodeId":"three"}]},
        "set":{"title":"Next","showImageInfo":true},"unset":["canvasTitle"]
    }});
    let (first, second) = tokio::join!(
        f.api(Method::PATCH, key, patch.clone()),
        f.api(Method::PATCH, key, patch.clone())
    );
    assert_ne!(first["replayed"], second["replayed"]);
    assert_eq!(first["result"], second["result"]);
    assert_eq!(first["revision"], 2);
    let saved = f.api(Method::GET, key, Value::Null).await;
    let p = &saved["project"];
    assert_eq!(p["title"], "Next");
    assert_eq!(
        p["nodes"],
        json!([{"id":"three","title":"C"},{"id":"one","title":"A"}])
    );
    assert_eq!(p["connections"][0]["id"], "new");
    assert_eq!(p["untouched"], doc["untouched"]);
    assert!(p.get("canvasTitle").is_none());
    let mut collision = patch.clone();
    collision["delta"]["set"]["title"] = json!("collision");
    assert_eq!(
        f.call(Method::PATCH, key, collision).await.0,
        StatusCode::CONFLICT
    );
    let mut stale = patch.clone();
    stale["opId"] = json!("new-op-old-rev");
    let (status, error) = f.call(Method::PATCH, key, stale).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["reason"], "stale_revision");
    let snapshots = f.history("edits").await;
    assert_eq!(snapshots["snapshots"].as_array().unwrap().len(), 1);
    let path = format!(
        "{key}/history/{}/restore",
        snapshots["snapshots"][0]["id"].as_str().unwrap()
    );
    let original = f.api(Method::POST, &path, json!({"revision":2})).await;
    assert_eq!(original["project"]["nodes"], doc["nodes"]);
    assert_eq!(original["project"]["connections"], doc["connections"]);
    assert_eq!(original["project"]["revision"], 3);
    assert_eq!(f.api(Method::PATCH, key, patch).await["replayed"], true);
    assert_eq!(
        f.api(Method::GET, key, Value::Null).await["project"]["title"],
        "Initial"
    );
}

#[tokio::test]
async fn refused_delta_never_displaces_a_draft_or_keeps_a_false_receipt() {
    let f = Fixture::new().await;
    f.canvas("other", json!({"title":"A","nodes":[{"id":"a"}]}))
        .await;
    let path = "/canvas-projects/other";
    f.resource("elsewhere", "secret-photo").await;
    let req = |delta: Value| json!({"opId":"same-retry","expectedRevision":1,"delta":delta});
    for d in [
        json!({"set":{"projectId":f.project}}),
        json!({"set":{"userId":"elsewhere"}}),
        json!({"set":{"revision":91}}),
        json!({"unset":["nodes"]}),
        json!({"nodes":{"upsert":[{"id":"a"},{"id":"a"}]}}),
        json!({"nodes":{"remove":["unknown"]}}),
        json!({"nodes":{"order":[]}}),
        json!({"connections":{"upsert":[{"id":"bad","fromNodeId":"a","toNodeId":"missing"}]}}),
        json!({"nodes":{"remove":["a"],"upsert":[{"id":"a"}]}}),
        json!({"set":{"title":"rename"},"unset":["title"]}),
    ] {
        let (s, v) = f.call(Method::PATCH, path, req(d.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{d} {v}");
    }
    let delta =
        json!({"nodes":{"upsert":[{"id":"a","metadata":{"storageKey":"resource:secret-photo"}}]}});
    assert_eq!(
        f.call(Method::PATCH, path, req(delta)).await.0,
        StatusCode::FORBIDDEN
    );
    let before = f.api(Method::GET, path, Value::Null).await;
    assert_eq!(before["project"]["revision"], 1);
    assert_eq!(before["project"]["nodes"], json!([{"id":"a"}]));
    assert_eq!(
        f.api(Method::PATCH, path, req(json!({"set":{"title":"B"}})))
            .await["revision"],
        2
    );
}

#[tokio::test]
async fn group_cards_filter_members_before_paging_and_follow_edits() {
    let f = Fixture::new().await;
    for (id, name, count) in [
        ("part", "Second chapter", 6),
        (f.project.as_str(), "Series", 1),
    ] {
        let nodes:Vec<Value>=(0..count).map(|n|json!({"id":format!("n{n}"),"type":"image","metadata":{"storageKey":format!("resource:item-{n}"),"content":"https://sample.invalid/signed?test=private","prompt":"hidden"}})).collect();
        f.canvas(
            id,
            json!({"title":name,"projectId":f.project,"nodes":nodes}),
        )
        .await;
    }
    f.canvas("other", json!({"title":"Other","nodes":[]})).await;
    let url = "/canvas-projects?groupBy=workspace&folderId=root&sort=nodes&pageSize=1";
    let cards = f.api(Method::GET, url, Value::Null).await;
    assert_eq!(cards["total"], 2);
    assert_eq!(cards["hasMore"], true);
    let card = &cards["projects"][0];
    assert_eq!(card["title"], "Series");
    assert_eq!(card["id"], f.project);
    assert_eq!(card["nodeCount"], 7);
    assert_eq!(card["canvasCount"], 2);
    assert_eq!(card["previewNodes"].as_array().unwrap().len(), 4);
    assert!(!card.to_string().contains("private") && !card.to_string().contains("hidden"));
    let filtered = f
        .api(Method::GET, &format!("{url}&q=chapter"), Value::Null)
        .await;
    assert_eq!(filtered["projects"][0], *card);
    assert_eq!(filtered["total"], 1);
    let children = f
        .api(
            Method::GET,
            &format!("/canvas-projects?workspaceProjectId={}&page=1", f.project),
            Value::Null,
        )
        .await;
    assert_eq!(children["total"], 2);
    assert_eq!(children["projects"][0]["id"], f.project);
    assert_eq!(
        f.api(Method::GET, &format!("{url}&page=2"), Value::Null)
            .await["projects"][0]["id"],
        "other"
    );
    f.api(
        Method::PATCH,
        "/canvas-projects/part",
        json!({"opId":"edit-card","expectedRevision":1,"delta":{"nodes":{"remove":["n0","n1"]}}}),
    )
    .await;
    let after = f.api(Method::GET, url, Value::Null).await;
    assert_eq!(after["projects"][0]["nodeCount"], 5);
    f.api(Method::DELETE, "/canvas-projects/part", Value::Null)
        .await;
    assert_eq!(
        f.api(Method::GET, url, Value::Null).await["projects"][0]["canvasCount"],
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM rs_canvas_summaries WHERE canvas_id='part'"
        )
        .fetch_one(f.db.pool())
        .await
        .unwrap(),
        0
    );
}
