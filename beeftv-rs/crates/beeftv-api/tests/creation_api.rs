#[allow(dead_code)]
mod support;

use axum::{Router, http::Method};
use serde_json::{Value, json};
use support::{account_app, register, request};
struct Client<'a>(&'a Router, &'a str);
impl Client<'_> {
    async fn call(&self, method: Method, url: &str, data: Value, code: u16) -> Value {
        let (status, body) = request(
            self.0,
            method,
            &format!("/api{url}"),
            self.1,
            (!data.is_null()).then_some(data),
        )
        .await;
        assert_eq!(status.as_u16(), code, "{url}: {body}");
        assert_eq!(body["code"] == 0, code == 200);
        if code == 200 {
            body["data"].clone()
        } else {
            body
        }
    }
    async fn get(&self, url: &str) -> Value {
        self.call(Method::GET, url, Value::Null, 200).await
    }
    async fn post(&self, url: &str, body: Value) -> Value {
        self.call(Method::POST, url, body, 200).await
    }
    async fn run(&self) -> (String, Value, Value) {
        let input = json!({"clientKey":"one","state":{"idea":"夜景"}});
        let first = self.post("/creation-runs", input.clone()).await;
        assert_eq!(self.post("/creation-runs", input).await, first);
        self.call(
            Method::POST,
            "/creation-runs",
            json!({"clientKey":"one","state":{"idea":"昼"}}),
            409,
        )
        .await;
        let path = format!("/creation-runs/{}", first["run"]["id"].as_str().unwrap());
        let claimed = self
            .post(
                &format!("{path}/claim"),
                json!({"owner":"writer","expectedEpoch":0}),
            )
            .await;
        let guard = json!({"owner":"writer","executionEpoch":claimed["executionEpoch"]});
        (path, claimed, guard)
    }
    async fn models(&self) {
        let path = "/workspace/model-config";
        let config = json!({"channels":[{"enabled":true,"name":"Fixture","id":"qa","models":["voice","ink"],
            "apiKey":"private-fixture-key","baseUrl":"http://127.0.0.1:1","interfaceType":"chat-completion"}]});
        self.call(
            Method::PUT,
            path,
            json!({"config":config,"expectedRevision":self.get(path).await["revision"]}),
            200,
        )
        .await;
    }
}

#[tokio::test]
async fn conversation_round_trip_removes_blobs_rejects_stale_writes_and_prevents_resurrection() {
    let (app, owner) = account_app().await;
    let guest = register(&app, "other-create").await;
    let c = Client(&app, &owner);
    let other = Client(&app, &guest);
    let path = "/creation-conversations/doc1";
    let list = "/creation-conversations";
    let import = "/creation-conversations/import";
    let doc = json!({"id":"doc1","title":" 雨景 ","messages":[{"id":"m1","role":"user","mode":"text","content":"正文",
        "attachments":[{"url":"blob:preview","storageKey":"resource:old"}]},
        {"id":"m2","role":"assistant","taskIds":["t","t"],"resultUrls":["data:image/png;base64,abc","/api/resources/old/file"]}]});
    let legacy = json!({"document":doc,"operationId":"legacy:doc1"});
    let (a, b) = tokio::join!(
        c.post(import, legacy.clone()),
        c.post(import, legacy.clone())
    );
    assert_ne!(a["imported"], b["imported"]);
    let stored = c.get(path).await;
    assert_eq!(stored["document"]["title"], "雨景");
    assert_eq!(stored["document"]["messages"][1]["taskIds"], json!(["t"]));
    assert_eq!(
        stored["document"]["messages"][0]["attachments"][0],
        json!({"storageKey":"resource:old"})
    );
    assert_eq!(
        stored["document"]["messages"][1]["resultUrls"],
        json!(["/api/resources/old/file"])
    );
    assert_eq!(other.get(list).await["conversations"], json!([]));
    other.call(Method::GET, path, Value::Null, 404).await;
    c.call(
        Method::POST,
        import,
        json!({"operationId":"legacy:doc1","document":{"id":"doc2"}}),
        409,
    )
    .await;
    let save = json!({"expectedRevision":1,"document":{"id":"doc1","title":"新稿","messages":[]}});
    let edited = c.call(Method::PUT, path, save.clone(), 200).await;
    assert_eq!(edited["revision"], 2);
    assert_eq!(c.call(Method::PUT, path, save, 200).await, edited);
    c.call(
        Method::PUT,
        path,
        json!({"expectedRevision":1,"document":doc}),
        409,
    )
    .await;
    for bad in [
        json!({"id":"other"}),
        json!({"id":"doc1","messages":[{"id":"x","role":"user"},{"id":"x","role":"user"}]}),
        json!({"id":"doc1","config":{"apiKey":"invalid"}}),
        json!({"id":"doc1","attachments":[{"url":"blob:bad"}]}),
    ] {
        c.call(
            Method::PUT,
            path,
            json!({"expectedRevision":2,"document":bad}),
            400,
        )
        .await;
    }
    c.call(
        Method::DELETE,
        &format!("{path}?expectedRevision=1"),
        Value::Null,
        409,
    )
    .await;
    let deleted = c
        .call(
            Method::DELETE,
            &format!("{path}?expectedRevision=2"),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(deleted["deleted"], true);
    assert!(deleted["document"].is_null());
    assert_eq!(c.post(import, legacy).await["deleted"], true);
    let rejected = c
        .call(
            Method::PUT,
            path,
            json!({"expectedRevision":3,"document":doc}),
            409,
        )
        .await;
    assert_eq!(rejected["reason"], "conversation_deleted");
    assert_eq!(
        c.get(list).await,
        json!({"conversations":[],"deletedIds":["doc1"]})
    );
}

#[tokio::test]
async fn message_binding_uses_only_original_task_and_is_replay_safe() {
    let (app, owner) = account_app().await;
    let c = Client(&app, &owner);
    let tid=c.post("/tasks",json!({"type":"canvas_text","input":{"replay":true,"metadata":{"source":"create-page","conversationId":"p","messageId":"reply"}}})).await["id"].as_str().unwrap().to_string();
    let path = "/creation-conversations/p";
    c.call(Method::PUT,path,json!({"expectedRevision":0,"document":{"id":"p","messages":[{"id":"reply","role":"assistant","taskIds":[tid]}]}}),200).await;
    let mut body = json!({"opId":format!("attach-message:{tid}:reply:0"),"params":{"taskId":tid,"messageId":"reply","conversationId":"p","outputIndex":0}});
    let op = "/ops/conversation.message.attach";
    c.call(Method::POST, op, body.clone(), 409).await;
    c.post(
        &format!("/tasks/{tid}/text-replay-complete"),
        json!({"text":"雨停了"}),
    )
    .await;
    let (first, again) = tokio::join!(c.post(op, body.clone()), c.post(op, body.clone()));
    assert_ne!(first["replayed"], again["replayed"]);
    let saved = c.get(path).await;
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["document"]["messages"][0]["content"], "雨停了");
    assert_eq!(first["result"]["conversation"], saved["document"]);
    body["params"]["conversationId"] = json!("wrong");
    c.call(Method::POST, op, body, 409).await;
}

#[tokio::test]
async fn lease_rejects_another_owner_and_stale_epoch_after_reclaim() {
    let (app, owner) = account_app().await;
    let guest = register(&app, "anotherwriter").await;
    let c = Client(&app, &owner);
    let (path, run, guard) = c.run().await;
    let other = Client(&app, &guest);
    other.call(Method::GET, &path, Value::Null, 404).await;
    assert_eq!(other.get("/creation-runs").await["runs"], json!([]));
    let req = json!({"expectedEpoch":1,"owner":"next"});
    c.call(Method::POST, &format!("{path}/claim"), req.clone(), 409)
        .await;
    assert!(
        c.post(&format!("{path}/heartbeat"), guard.clone()).await["leaseExpiresAt"].is_string()
    );
    let mut update = guard.clone();
    update["state"] = json!({"step":2});
    update["revision"] = run["revision"].clone();
    update["status"] = json!("paused");
    let saved = c.call(Method::PATCH, &path, update.clone(), 200).await;
    c.call(Method::PATCH, &path, update, 409).await;
    c.post(&format!("{path}/release"), guard.clone()).await;
    let current = c.post(&format!("{path}/claim"), req).await;
    assert_eq!(current["executionEpoch"], 2);
    assert_eq!(current["state"], saved["state"]);
    c.call(Method::POST, &format!("{path}/heartbeat"), guard, 409)
        .await;
    assert_eq!(c.get(&path).await["run"], current);
}

#[tokio::test]
async fn approval_is_bound_to_model_and_batch_rejection_does_not_partially_approve() {
    let (app, owner) = account_app().await;
    let c = Client(&app, &owner);
    c.models().await;
    let (path, _, guard) = c.run().await;
    let prepare = format!("{path}/submissions/prepare");
    let approve = format!("{path}/submissions/approve");
    let execute = format!("{path}/execute");
    let mut req = guard.clone();
    req["itemKey"] = json!("stage:plan");
    req["request"] = json!({"type":"canvas_text","operation":"text","model":"ink","prompt":"雨","input":{"mode":"text","prompt":"雨","config":{"channelId":"qa","apiKey":"not-persisted"}}});
    let record = c.post(&prepare, req.clone()).await;
    assert_eq!(record, c.post(&prepare, req.clone()).await);
    assert!(!record.to_string().contains("persisted"));
    req["request"]["prompt"] = json!("晴");
    req["request"]["input"]["prompt"] = json!("晴");
    c.call(Method::POST, &prepare, req, 409).await;
    let mut action = guard.clone();
    action["submissionId"] = record["id"].clone();
    c.call(Method::POST, &execute, action.clone(), 409).await;
    let mut batch = guard.clone();
    batch["submissionIds"] = json!([record["id"], "absent"]);
    c.call(Method::POST, &approve, batch.clone(), 404).await;
    assert!(c.get(&path).await["submissions"][0]["approvedAt"].is_null());
    batch["submissionIds"] = json!([record["id"]]);
    c.post(&approve, batch).await;
    c.models().await;
    c.call(Method::POST, &execute, action, 409).await;
    assert!(c.get(&path).await["submissions"][0]["taskId"].is_null());
}

#[tokio::test]
async fn proposal_limits_commit_to_approved_nodes_and_preserves_user_edits() {
    let (app, owner) = account_app().await;
    let c = Client(&app, &owner);
    let (path, run, guard) = c.run().await;
    let approve = format!("{path}/proposal-approve");
    let snapshot = format!("{path}/canvas-snapshot");
    let commit = format!("{path}/canvas-commit");
    c.call(Method::POST, &format!("{path}/canvas"), guard.clone(), 409)
        .await;
    let mut proposal = guard.clone();
    proposal["revision"] = run["revision"].clone();
    proposal["proposalVersion"] = json!(1);
    proposal["proposal"] = json!({"title":"雨夜"});
    proposal["ops"] = json!([{"type":"delete_node","id":"note"}]);
    c.call(Method::POST, &approve, proposal.clone(), 400).await;
    proposal["ops"] = json!([{"type":"add_node","id":"note","nodeType":"text","title":"旁白","metadata":{"content":"雨夜"}}]);
    c.post(&approve, proposal.clone()).await;
    let view = c.post(&format!("{path}/canvas"), guard.clone()).await;
    let canvas = view["canvasId"].as_str().unwrap();
    let start = c.get(&snapshot).await;
    let mut write = guard.clone();
    write["expectedSnapshotHash"] = start["snapshotHash"].clone();
    write["document"] = start["document"].clone();
    write["document"]["nodes"] = json!([{"id":"note","type":"text","title":"旁白","position":{"x":0,"y":0},"width":340,"height":240,
        "metadata":{"content":"篡改","status":"idle"}}]);
    c.call(Method::POST, &commit, write.clone(), 409).await;
    write["document"]["nodes"][0]["metadata"]["content"] = json!("雨夜");
    c.post(&commit, write.clone()).await;
    c.call(Method::POST, &commit, write.clone(), 409).await;
    proposal["revision"] = view["run"]["revision"].clone();
    proposal["proposalVersion"] = json!(2);
    proposal["ops"] =
        json!([{"type":"update_node","id":"note","patch":{"metadata":{"content":"清晨"}}}]);
    c.post(&approve, proposal).await;
    let doc_path = format!("/canvas-projects/{canvas}");
    let mut doc = c.get(&doc_path).await;
    doc["project"]["nodes"][0]["metadata"]["content"] = json!("手工改写");
    c.call(Method::PUT, &doc_path, doc, 200).await;
    let latest = c.get(&snapshot).await;
    write["expectedSnapshotHash"] = latest["snapshotHash"].clone();
    write["document"] = latest["document"].clone();
    write["document"]["nodes"][0]["metadata"]["content"] = json!("清晨");
    c.call(Method::POST, &commit, write, 409).await;
    assert_eq!(c.get(&snapshot).await, latest);
}
