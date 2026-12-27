#[allow(dead_code)]
mod support;

use axum::{Router, http::Method};
use serde_json::{Value, json};
use support::{account_app, register, request};

struct Client<'a>(&'a Router, &'a str);

impl Client<'_> {
    async fn call(&self, method: Method, path: &str, body: Value, expected: u16) -> Value {
        let (status, res) = request(
            self.0,
            method,
            &format!("/api{path}"),
            self.1,
            (!body.is_null()).then_some(body),
        )
        .await;
        assert_eq!(status.as_u16(), expected, "{path}: {res}");
        assert_eq!(res["code"] == 0, expected == 200, "{path}: {res}");
        res["data"].clone()
    }
    async fn get(&self, path: &str) -> Value {
        self.call(Method::GET, path, Value::Null, 200).await
    }
    async fn post(&self, path: &str, body: Value) -> Value {
        self.call(Method::POST, path, body, 200).await
    }
    async fn project(&self, name: &str) -> String {
        self.post(
            "/projects",
            json!({"name":name,"type":"short-drama","defaultImageModel":"ink"}),
        )
        .await["project"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn chapter(&self, p: &str) -> String {
        self.post(
            &format!("/projects/{p}/units"),
            json!({"title":"第一章","sourceText":"雨夜"}),
        )
        .await["unit"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
async fn library_filters_all_matches_before_sorting_and_slicing() {
    let (app, owner) = account_app().await;
    let c = Client(&app, &owner);
    let first = c
        .post(
            "/projects",
            json!({"name":"A light","description":"Daybreak","type":"short-drama"}),
        )
        .await;
    let last=c.post("/projects",json!({"name":"Z scene","styleProfileJson":"{\"title\":\"Daybreak\"}","type":"short-drama"})).await;
    c.project("Outside").await;
    let id = last["project"]["id"].as_str().unwrap();
    let chapter = c.chapter(id).await;
    c.call(
        Method::PATCH,
        &format!("/projects/{id}/units/{chapter}"),
        json!({"status":"completed"}),
        200,
    )
    .await;
    let best = c
        .get("/projects?page=1&pageSize=1&sort=progress&status=active&q=daybreak")
        .await;
    assert_eq!(best["total"], 2);
    assert_eq!(best["hasMore"], true);
    assert_eq!(best["projects"][0]["project"]["id"], id);
    assert_eq!(best["projects"][0]["completedUnitCount"], 1);
    let by_name = c
        .get("/projects?pageSize=1&sort=name&status=all&q=Daybreak")
        .await;
    assert_eq!(by_name["projects"][0]["project"]["id"], first["project"]["id"]);
    let inactive = c.get("/projects?status=archived&pageSize=5").await;
    assert_eq!(inactive["total"], 0);
    assert_eq!(
        c.get("/projects?q=mismatch&page=1").await["projects"],
        json!([])
    );
}

#[tokio::test]
async fn project_copy_keeps_settings_and_chapter_tree_with_new_ids() {
    let (app, owner) = account_app().await;
    let c = Client(&app, &owner);
    let id = c.project("项目").await;
    let p = format!("/projects/{id}");
    let draft = c.get(&format!("{p}/core")).await;
    assert_eq!(draft["project"]["defaultImageModel"], "ink");
    let edit = json!({"name":"长夜","aspectRatio":"16:9","defaultVideoModel":"movie","revision":draft["project"]["revision"]});
    c.call(Method::PATCH, &p, edit.clone(), 200).await;
    c.call(Method::PATCH, &p, edit, 409).await;
    let parent = c.chapter(&id).await;
    let child=c.post(&format!("{p}/units"),json!({"parentId":parent,"kind":"episode","title":"雨","sourceText":"<p>旧站</p>","position":1})).await;
    let origin = c.get(&p).await;
    assert_eq!(origin["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(origin["workflows"][0]["steps"].as_array().unwrap().len(), 6);
    assert_eq!(origin["units"][1]["id"], child["unit"]["id"]);
    let copy = c.post(&format!("{p}/duplicate"), json!({})).await;
    let copy_id = copy["project"]["id"].as_str().unwrap();
    let new = c.get(&format!("/projects/{copy_id}")).await;
    assert_ne!(new["project"]["name"], "长夜");
    assert_eq!(new["project"]["aspectRatio"], "16:9");
    assert_eq!(new["project"]["defaultVideoModel"], "movie");
    assert_eq!(new["workflows"], json!([]));
    assert_eq!(new["units"][1]["parentId"], new["units"][0]["id"]);
    assert_ne!(new["units"][0]["id"], parent);
    assert_ne!(new["units"][1]["id"], child["unit"]["id"]);
    let unit_id = new["units"][1]["id"].as_str().unwrap();
    assert_eq!(
        c.get(&format!("/projects/{copy_id}/units/{unit_id}")).await["unit"]["sourceText"],
        "<p>旧站</p>"
    );
    let page = c.get("/projects?page=1&pageSize=1").await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["projects"][0]["unitCount"], 2);
    assert_eq!(page["hasMore"], true);
    let empty = c.get("/projects?page=3&pageSize=1").await;
    assert_eq!(empty["total"], 2);
    assert_eq!(empty["projects"], json!([]));
    assert_eq!(empty["hasMore"], false);
}

#[tokio::test]
async fn chapter_import_order_and_edit_are_atomic_and_readable_after_reopen() {
    let (app, owner) = account_app().await;
    let c = Client(&app, &owner);
    let id = c.project("章节导入").await;
    let p = format!("/projects/{id}");
    let units = format!("{p}/units");
    let import = format!("{units}/import");
    c.call(
        Method::POST,
        &import,
        json!({"units":[{"title":"好"},{"title":"坏","parentId":"missing"}]}),
        404,
    )
    .await;
    assert_eq!(c.get(&units).await["units"], json!([]));
    let drafts = c
        .post(
            &import,
            json!({"units":[{"title":"夜","sourceText":"<p>夜 &amp; 水🌃</p>"},{"title":"昼"}]}),
        )
        .await;
    let a = drafts["units"][0]["id"].as_str().unwrap();
    let b = drafts["units"][1]["id"].as_str().unwrap();
    assert_eq!(drafts["units"][0]["wordCount"], 6);
    assert_eq!(drafts["units"][0]["sourceText"], "");
    assert_eq!(
        c.get(&format!("{units}/{a}")).await["unit"]["sourceText"],
        "<p>夜 &amp; 水🌃</p>"
    );
    let order = format!("{units}/reorder");
    c.call(Method::PATCH, &order, json!({"unitIds":[a,a]}), 400)
        .await;
    c.call(Method::PATCH, &order, json!({"unitIds":[b,a]}), 200)
        .await;
    c.call(
        Method::PATCH,
        &format!("{units}/{b}"),
        json!({"title":"黎明","sourceText":"破晓","status":"completed"}),
        200,
    )
    .await;
    let reopened = c.get(&units).await;
    assert_eq!(reopened["units"][0]["id"], b);
    assert_eq!(reopened["units"][1]["position"], 1);
    let workspace = c.get(&format!("{units}/{b}/workspace")).await;
    assert_eq!(workspace["unit"]["sourceText"], "破晓");
    let stats = c.get(&format!("{p}/overview")).await;
    assert_eq!(stats["metrics"]["totalWordCount"], 8);
    assert_eq!(stats["metrics"]["completedUnitCount"], 1);
    assert_eq!(stats["metrics"]["unitsWithoutShots"], 1);
    assert_eq!(stats["units"][0]["unit"]["title"], "黎明");
    c.call(Method::DELETE, &format!("{units}/{b}"), Value::Null, 200)
        .await;
    assert_eq!(
        c.get(&format!("{p}/overview")).await["metrics"]["unitCount"],
        1
    );
}

#[tokio::test]
async fn project_links_are_owner_scoped_and_legacy_snapshots_cannot_reattach_a_canvas() {
    let (app, owner) = account_app().await;
    let guest = register(&app, "otherworkspace").await;
    let c = Client(&app, &owner);
    let other = Client(&app, &guest);
    let a = c.project("画布甲").await;
    let b = c.project("画布乙").await;
    let first = c.chapter(&a).await;
    let second = c.chapter(&b).await;
    let p = format!("/projects/{a}");
    let q = format!("/projects/{b}");
    other.call(Method::GET, &p, Value::Null, 404).await;
    other
        .call(
            Method::POST,
            "/canvas-projects",
            json!({"project":{"projectId":a}}),
            404,
        )
        .await;
    let canvas = "/canvas-projects/paper";
    let created = c
        .call(
            Method::PUT,
            canvas,
            json!({"project":{"title":"画纸","projectId":a,"nodes":[{"id":"n"}]}}),
            200,
        )
        .await;
    assert_eq!(created["project"]["projectId"], a);
    let snap = c.post(&format!("{canvas}/history"), json!({})).await;
    let link = json!({"canvasId":"paper","unitId":first});
    let linked = c.post(&format!("{p}/canvas-links"), link.clone()).await;
    assert_eq!(linked, c.post(&format!("{p}/canvas-links"), link).await);
    other.call(Method::DELETE, canvas, Value::Null, 404).await;
    assert_eq!(c.get(&p).await["unitCanvasCounts"][first.as_str()], 1);
    assert_eq!(
        c.get(&format!("{p}/canvases")).await["canvasUnitLinks"][0]["unitId"],
        first
    );
    c.call(
        Method::POST,
        &format!("{p}/canvas-links"),
        json!({"canvasId":"paper","unitId":second}),
        404,
    )
    .await;
    let link = json!({"canvasId":"paper","unitId":second,"role":"production"});
    c.post(&format!("{q}/canvas-links"), link.clone()).await;
    assert_eq!(c.get(&p).await["canvases"], json!([]));
    assert_eq!(
        c.get(&format!("{q}/units")).await["canvasCounts"][second.as_str()],
        1
    );
    c.call(
        Method::PUT,
        canvas,
        json!({"project":created["project"]}),
        409,
    )
    .await;
    c.call(
        Method::DELETE,
        &format!("{q}/canvas-links/paper/units/{second}"),
        Value::Null,
        200,
    )
    .await;
    assert_eq!(c.get(&q).await["canvasUnitLinks"], json!([]));
    c.call(
        Method::DELETE,
        &format!("{q}/canvases/paper"),
        Value::Null,
        200,
    )
    .await;
    let unlinked = c.get(canvas).await;
    let snapshot = snap["snapshot"]["id"].as_str().unwrap();
    let restored = c
        .post(
            &format!("{canvas}/history/{snapshot}/restore"),
            json!({"revision":unlinked["project"]["revision"]}),
        )
        .await;
    assert_eq!(restored["project"]["nodes"][0]["id"], "n");
    assert!(restored["project"]["projectId"].is_null());
    assert!(restored["project"]["workspaceProjectId"].is_null());
    c.post(&format!("{q}/canvas-links"), link).await;
    c.call(Method::DELETE, &q, Value::Null, 200).await;
    assert!(c.get(canvas).await["project"]["projectId"].is_null());
    c.call(Method::GET, &q, Value::Null, 404).await;
}
