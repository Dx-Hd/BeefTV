use super::*;
use beeftv_db::repo_skills::{self as library, Metadata, Source};

const QUOTE: &str = "/api/team/storyboard-generation/quote";
const SUBMIT: &str = "/api/team/storyboard-generation/submit";

async fn attach(f: &Fixture) -> Value {
    let files=[
        ("SKILL.md","主说明。必须先读取 docs/style.md\n雨夜节奏参考 references/rain.txt\n对白参考 references/speech.md\n需要阅读 scripts/secret.md\n需要阅读 assets/cover.md"),
        ("docs/style.md","强制风格：背光剪影"),
        ("references/rain.txt","雨夜规则：路面必须有反光"),
        ("references/speech.md","不相关的对白范例"),
        ("scripts/secret.md","脚本内容不可注入"),
        ("assets/cover.md","封面不可注入"),
        ("references/not-linked.md","未引用文档不可注入"),
    ].into_iter().map(|(k,v)|(k.into(),v.as_bytes().to_vec())).collect();
    let skill = library::install(
        &f.s.db,
        &f.s.workspace_id,
        Metadata {
            name: "镜头规范".into(),
            description: "参考文档".into(),
            tag: "drama".into(),
            private: true,
            ..Default::default()
        },
        Source {
            kind: "zip".into(),
            ..Default::default()
        },
        "v1",
        files,
    )
    .await
    .unwrap();
    let me = get(&f.app, &f.token, "/api/team/me").await;
    let data = json!({"memberId":me["id"],"skillId":skill["skillId"],"versionId":skill["versionId"],"contentHash":skill["contentHash"],"expectedRevision":0});
    post_ok(&f.app, &f.token, "/api/team/skills/grants", data.clone()).await;
    data
}

async fn save_user_prompt(f: &Fixture, prompt: &str) {
    let mut doc = get(&f.app, &f.token, "/api/team/canvases/doc").await;
    doc["nodes"][1]["metadata"]["composerContent"] = json!(prompt);
    ok(
        &f.app,
        &f.token,
        Method::PUT,
        "/api/team/canvases/doc",
        json!({
            "revision":doc["revision"],"document":{"nodes":doc["nodes"]}
        }),
    )
    .await;
}

fn target() -> Value {
    json!({"canvasId":"doc","nodeId":"board","modelKey":MODEL,"maxOutputTokens":500})
}
async fn quoted(f: &Fixture, op: &str) -> Value {
    let q = post_ok(&f.app, &f.token, QUOTE, target()).await;
    let mut b = target();
    for key in [
        "canvasRevision",
        "configRevision",
        "contextHash",
        "rowsHash",
        "confirmation",
    ] {
        b[key] = q[key].clone();
    }
    b["operationId"] = json!(op);
    b["confirmed"] = json!(true);
    b["confirmedPoints"] = q["pricing"]["points"].clone();
    b["rateRevision"] = q["pricing"]["rateRevision"].clone();
    b
}

#[tokio::test]
async fn storyboard_explicit_slash_and_at_mentions_send_only_linked_and_permitted_skill_docs() {
    let f = fixture().await;
    let grant = attach(&f).await;
    let explicit = format!("@[skill:{}]", field(&grant, "skillId"));
    let outsider = join(&f, "ungranted", "editor").await;
    for (i, mention) in ["@镜头规范", "/镜头规范", &explicit].iter().enumerate() {
        let prompt = format!("{mention}，拍雨夜长街");
        save_user_prompt(&f, &prompt).await;
        deny(
            &f.app,
            &field(&outsider, "session"),
            Method::POST,
            QUOTE,
            target(),
        )
        .await;
        let op = format!("skill-{i}");
        let body = quoted(&f, &op).await;
        let receipt = post_ok(&f.app, &f.token, SUBMIT, body.clone()).await;
        let status = wait_status(
            &f,
            &format!("/api/team/storyboard-generation/by-operation/{op}"),
        )
        .await;
        assert_eq!(status["receipt"]["status"], "settled", "{status}");
        let task_id = field(&receipt["receipt"], "taskId");
        let task = repo::get_task(f.s.db.pool(), &f.s.workspace_id, &task_id)
            .await
            .unwrap();
        assert!(task.is_none());
        assert_eq!(
            post_ok(&f.app, &f.token, SUBMIT, body).await["replayed"],
            true
        );
        let calls = f.seen.lock().unwrap();
        assert_eq!(calls.len(), i + 1);
        let messages = calls[i]["messages"].as_array().unwrap();
        let prompt = messages.iter().find_map(|item| item["content"].as_str()
            .filter(|v| v.contains("【用户任务】"))).unwrap();
        assert!(prompt.contains(r#"<skill-file path="docs/style.md">"#));
        assert!(prompt.contains(r#"<skill-file path="references/rain.txt">"#));
        let sent = calls[i].to_string();
        for expected in [
            "主说明",
            "强制风格：背光剪影",
            "雨夜规则：路面必须有反光",
            "【用户任务】",
            "拍雨夜长街",
        ] {
            assert!(sent.contains(expected), "{expected}");
        }
        for blocked in [
            "不相关的对白范例",
            "脚本内容不可注入",
            "封面不可注入",
            "未引用文档不可注入",
            "@[skill:",
            "teamSkillProof",
        ] {
            assert!(!sent.contains(blocked), "{blocked}");
        }
    }
    assert_eq!(
        get(&f.app, &f.token, "/api/team/points").await["account"]["balance"],
        91
    );
}

#[tokio::test]
async fn renewed_grants_require_new_quote_and_file_drift_blocks_initial_dispatch() {
    let f = fixture().await;
    let mut grant = attach(&f).await;
    save_user_prompt(&f, "/镜头规范 拍雨夜").await;
    let old = quoted(&f, "stale").await;
    grant["expectedRevision"] = json!(1);
    post_ok(&f.app, &f.token, "/api/team/skills/grants", grant.clone()).await;
    deny(&f.app, &f.token, Method::POST, SUBMIT, old.clone()).await;
    let current = quoted(&f, "drift").await;
    assert_ne!(old["contextHash"], current["contextHash"]);
    assert_ne!(old["confirmation"], current["confirmation"]);
    assert_eq!(
        get(&f.app, &f.token, "/api/team/points").await["account"]["balance"],
        100
    );
    // Simulate the file manifest changing after admission but before a worker
    // can claim the job. The billed provider must never receive this request.
    sqlx::query(
        "CREATE TRIGGER stale_skill_file AFTER INSERT ON rs_team_jobs WHEN NEW.scene='storyboard'
        BEGIN UPDATE skill_files SET sha256=printf('%064d',0) WHERE path='docs/style.md'; END",
    )
    .execute(f.s.db.pool())
    .await
    .unwrap();
    let admitted = post_ok(&f.app, &f.token, SUBMIT, current.clone()).await;
    let task = field(&admitted["receipt"], "taskId");
    let state = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state = get(
                &f.app,
                &f.token,
                "/api/team/storyboard-generation/by-operation/drift",
            )
            .await;
            if !matches!(state["taskStatus"].as_str(), Some("running" | "queued")) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(state["taskStatus"], "failed", "{state}");
    assert_eq!(state["receipt"]["status"], "refunded", "{state}");
    let team = field(&get(&f.app, &f.token, "/api/team/me").await, "teamId");
    assert_eq!(
        repo::get_task(f.s.db.pool(), &team, &task)
            .await
            .unwrap()
            .unwrap()
            .error_code,
        "REQUEST_NOT_SENT"
    );
    assert!(post_ok(&f.app, &f.token, SUBMIT, current).await["replayed"] == true);
    assert!(f.seen.lock().unwrap().is_empty());
    assert_eq!(
        get(&f.app, &f.token, "/api/team/points").await["account"]["balance"],
        100
    );
    deny(&f.app, &f.token, Method::POST, QUOTE, target()).await;
}

#[tokio::test]
async fn package_requirements_or_access_changes_cannot_silently_drop_named_skill() {
    let f = fixture().await;
    let grant = attach(&f).await;
    save_user_prompt(&f, "@镜头规范 请拍雨夜").await;
    let b = quoted(&f, "changed-requirements").await;
    sqlx::query("UPDATE skill_versions SET market_release_json=? WHERE id=?")
        .bind(json!({"requirements":["model.image"]}).to_string())
        .bind(field(&grant, "versionId"))
        .execute(f.s.db.pool())
        .await
        .unwrap();
    deny(&f.app, &f.token, Method::POST, SUBMIT, b).await;
    deny(&f.app, &f.token, Method::POST, QUOTE, target()).await;
    assert!(f.seen.lock().unwrap().is_empty());
    assert_eq!(
        get(&f.app, &f.token, "/api/team/points").await["account"]["balance"],
        100
    );
}
