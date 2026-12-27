use beeftv_db::repo::{
    self, CreateProjectInput, CreateProjectUnitInput, CreateResourceInput, CreateTaskInput,
    CreateVoiceProfileInput, UpsertProviderSettingInput, UpsertSkillInput,
};
use beeftv_db::{Database, DbError, CURRENT_SCHEMA_VERSION};

const GO_V59_SCHEMA_SQL: &str = include_str!("fixtures/go_v59_schema.sql");

async fn table_count(db: &Database) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn real_go_v59_108_table_bidirectional_interop() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();

    // Load exact DDL exported from Go `database.MigrateLocalSchema` (v59).
    sqlx::raw_sql(GO_V59_SCHEMA_SQL)
        .execute(pool)
        .await
        .expect("real Go v59 DDL should load cleanly");

    let initial_tables = table_count(&db).await;
    assert!(
        initial_tables >= 100,
        "expected real Go v59 to create >= 100 tables, got {initial_tables}"
    );
    let status_before = db.schema_status().await.unwrap();
    assert_eq!(status_before.current, CURRENT_SCHEMA_VERSION);
    assert!(status_before.ready);

    // Rust `ensure_core_tables()` must be strictly additive and preserve v59 ledger & tables.
    db.ensure_core_tables().await.unwrap();
    let tables_after = table_count(&db).await;
    assert!(
        tables_after >= initial_tables,
        "ensure_core_tables must not drop Go tables: before={initial_tables}, after={tables_after}"
    );
    let status_after = db.schema_status().await.unwrap();
    assert_eq!(status_after.current, 59);
    assert!(status_after.ready);

    // 1. workspaces
    let ws = repo::ensure_default_workspace(pool).await.unwrap();
    assert_eq!(repo::ensure_default_workspace(pool).await.unwrap().id, ws.id);

    // 2. projects & project_units
    let proj = repo::create_project(
        pool,
        &ws.id,
        CreateProjectInput {
            name: "越界共鸣-Go互通".into(),
            project_type: "short_drama".into(),
            aspect_ratio: "16:9".into(),
            source_type: "original".into(),
            description: "真实 Go v59 DDL 验证".into(),
            folder_id: String::new(),
            cover_resource_id: String::new(),
            style_preset_id: String::new(),
            style_profile_json: "{}".into(),
        },
    )
    .await
    .unwrap();
    let unit = repo::create_project_unit(
        pool,
        &ws.id,
        &proj.id,
        CreateProjectUnitInput {
            parent_id: String::new(),
            kind: "episode".into(),
            title: "第一集".into(),
            source_text: "雨夜霓虹街角".into(),
            position: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(unit.word_count, 6);

    // 3. canvas_library_folders / asset_folders / project_folders
    let canvas_folder =
        repo::create_library_folder(pool, &ws.id, "canvas", "第一季".into(), String::new(), 0)
            .await
            .unwrap();
    let asset_folder =
        repo::create_library_folder(pool, &ws.id, "asset", "角色卡".into(), String::new(), 0)
            .await
            .unwrap();
    let project_folder =
        repo::create_library_folder(pool, &ws.id, "project", "短剧目录".into(), String::new(), 0)
            .await
            .unwrap();
    assert_eq!(canvas_folder.scope, "canvas");
    assert_eq!(asset_folder.scope, "asset");
    assert_eq!(project_folder.scope, "project");

    // 4. canvas_projects & canvas_snapshots (optimistic lock + restore)
    let canvas = repo::create_canvas_project(
        pool,
        &ws.id,
        None,
        "分镜画布1".into(),
        r#"{"nodes":[{"id":"n1"}],"connections":[]}"#.into(),
        proj.id.clone(),
        canvas_folder.id.clone(),
    )
    .await
    .unwrap();
    let snap1 = repo::create_canvas_snapshot(
        pool,
        &ws.id,
        &canvas.id,
        canvas.revision,
        canvas.title.clone(),
        canvas.payload_json.clone(),
        "commit",
    )
    .await
    .unwrap();
    let v2 = repo::update_canvas_project(
        pool,
        &ws.id,
        &canvas.id,
        Some("分镜画布2".into()),
        Some(r#"{"nodes":[{"id":"n1"},{"id":"n2"}],"connections":[]}"#.into()),
        Some(1),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(v2.revision, 2);
    assert!(matches!(
        repo::update_canvas_project(pool, &ws.id, &canvas.id, Some("stale".into()), None, Some(1))
            .await,
        Err(DbError::RevisionConflict {
            expected: 1,
            actual: 2
        })
    ));
    let restored = repo::restore_canvas_snapshot(pool, &ws.id, &canvas.id, &snap1.id, v2.revision)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.title, "分镜画布1");
    assert_eq!(restored.revision, 3);

    // 5. assets & resources (including real Go `e_tag` column!)
    let res = repo::create_resource(
        pool,
        &ws.id,
        CreateResourceInput {
            id: None,
            kind: "image".into(),
            provider: "local".into(),
            object_key: format!("{}/demo.png", ws.id),
            public_url: String::new(),
            mime_type: "image/png".into(),
            size: 128,
            width: 1024,
            height: 1024,
            duration_ms: 0,
            etag: "\"sha256-test\"".into(),
        },
    )
    .await
    .unwrap();
    let fetched_res = repo::get_resource(pool, &ws.id, &res.id)
        .await
        .unwrap()
        .expect("resource should load from real Go v59 table");
    assert_eq!(fetched_res.etag, "\"sha256-test\"");

    let asset = repo::create_asset(
        pool,
        &ws.id,
        "image".into(),
        "character".into(),
        "女主立绘".into(),
        format!(r#"{{"resourceId":"{}"}}"#, res.id),
        asset_folder.id.clone(),
    )
    .await
    .unwrap();
    let refs = repo::find_resource_references(pool, &ws.id, &res.id)
        .await
        .unwrap();
    assert!(
        !refs.is_empty(),
        "resource reference scan must find referencing asset"
    );
    assert!(repo::delete_asset(pool, &ws.id, &asset.id).await.unwrap());

    // 6. model_channels
    let ch = repo::upsert_provider_setting(
        pool,
        &ws.id,
        UpsertProviderSettingInput {
            id: None,
            provider: "openai".into(),
            name: "测试渠道".into(),
            base_url: "https://api.example.invalid/v1".into(),
            api_key_encrypted: Some("enc:v1:key".into()),
            secret_key_encrypted: Some("enc:v1:secret".into()),
            default_model: "gpt-4o-mini".into(),
            extra_json: "{}".into(),
            enabled: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(ch.provider, "openai");

    // 7. tasks & task_text_delta (singular real Go table!)
    let task = repo::create_task(
        pool,
        &ws.id,
        CreateTaskInput {
            project_id: proj.id.clone(),
            client_operation_id: Some("interop-op-1".into()),
            task_type: "text".into(),
            prompt: "写一段开场白".into(),
            operation: "script".into(),
            provider: "mock".into(),
            model: "mock-v1".into(),
            input_json: "{}".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(task.outcome.unwrap().phase, "running");
    let route: Option<i64> = sqlx::query_scalar("SELECT route_run FROM tasks WHERE id=?")
        .bind(&task.id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(route, Some(0), "首轮任务须与预留流水的轮次一致");
    repo::append_task_text_delta(pool, &ws.id, &task.id, 1, "雨夜")
        .await
        .unwrap();
    repo::append_task_text_delta(pool, &ws.id, &task.id, 2, "霓虹")
        .await
        .unwrap();
    let deltas = repo::list_task_text_deltas_after(pool, &ws.id, &task.id, 0)
        .await
        .unwrap();
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].content, "雨夜");
    assert_eq!(deltas[1].content, "霓虹");

    // 8. canvas_workflows / revisions / runs
    let wf = repo::create_workflow(pool, &ws.id, "分镜工作流".into(), "desc".into())
        .await
        .unwrap();
    let rev = repo::publish_workflow_version(
        pool,
        &ws.id,
        &wf.id,
        r#"{"steps":[]}"#.into(),
        Some("v1".into()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rev.revision, 1);
    let run = repo::create_workflow_run(
        pool,
        &ws.id,
        &wf.id,
        rev.revision,
        wf.name.clone(),
        rev.definition_json.clone(),
        "{}".into(),
    )
    .await
    .unwrap();
    assert!(repo::finish_workflow_run(pool, &run.id, "succeeded", r#"{"ok":true}"#)
        .await
        .unwrap());
    assert_eq!(repo::list_workflow_runs(pool, &ws.id, &wf.id).await.unwrap().len(), 1);

    // 9. skills
    let skill = repo::upsert_skill(
        pool,
        &ws.id,
        UpsertSkillInput {
            name: "悬疑分镜".into(),
            author_name: "local".into(),
            version_label: "1.0.0".into(),
            source_type: "local".into(),
            description: "测试技能".into(),
            instruction: "保持冷色调".into(),
            status: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(repo::list_skills(pool, &ws.id).await.unwrap().len(), 1);
    assert!(repo::delete_skill(pool, &ws.id, &skill.id).await.unwrap());

    // 10. dxtv_* team tables
    let user = repo::register_team_user_with_session(
        pool,
        "owner@example.invalid".into(),
        "制片人".into(),
        "pbkdf2$100000$aa$bb".into(),
        "session-hash-1".into(),
    )
    .await
    .unwrap();
    assert!(repo::resolve_team_user_by_session_hash(pool, "session-hash-1")
        .await
        .unwrap()
        .is_some());
    let actor = beeftv_db::repo_team_ledger::Principal::account(&ws.id, &user.id, "session-hash-1");
    let team = repo::create_team_with_owner_and_invite(
        pool,
        &ws.id,
        "第一制作组".into(),
        500,
        &user.id,
        &user.login,
        &user.display_name,
        Some("invite-hash-1"),
        Some(&actor),
    )
    .await
    .unwrap();
    assert_eq!(team.credit_balance, 500);
    let (updated_team, ev) = repo::append_team_credit(
        pool,
        &ws.id,
        &team.id,
        repo::TeamCreditChange {
            operation_id: "generation-interop",
            actor: &actor,
            delta: -120,
            note: "生成扣费",
            expected_balance: Some(500),
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(updated_team.credit_balance, 380);
    assert_eq!(ev.amount, -120);

    // 11. system_settings & voice_profiles
    repo::put_system_setting(pool, "appearance", r#"{"theme":"dark"}"#, &ws.id)
        .await
        .unwrap();
    assert_eq!(
        repo::get_system_setting(pool, "appearance")
            .await
            .unwrap()
            .as_deref(),
        Some(r#"{"theme":"dark"}"#)
    );
    let sample_profile = |sample_resource_id: String| CreateVoiceProfileInput {
        name: "旁白男声".into(),
        provider: "user_upload".into(),
        voice_key: format!("sample:{sample_resource_id}"),
        language: "zh-CN".into(),
        timbre: "沉稳".into(),
        sample_resource_id,
    };
    assert!(matches!(
        repo::create_voice_profile(pool, &ws.id, sample_profile(res.id.clone())).await,
        Err(DbError::Invalid(_))
    ));
    let sample = repo::create_resource(
        pool,
        &ws.id,
        CreateResourceInput {
            id: None,
            kind: "audio".into(),
            provider: "local".into(),
            object_key: format!("{}/voice.wav", ws.id),
            public_url: String::new(),
            mime_type: "audio/wav".into(),
            size: 32044,
            width: 0,
            height: 0,
            duration_ms: 1000,
            etag: "\"sha256-voice\"".into(),
        },
    )
    .await
    .unwrap();
    let vp = repo::create_voice_profile(pool, &ws.id, sample_profile(sample.id.clone()))
        .await
        .unwrap();
    assert_eq!(vp.sample_resource_id, sample.id);
    assert_eq!(repo::list_voice_profiles(pool, &ws.id).await.unwrap().len(), 1);
    assert!(repo::delete_voice_profile(pool, &ws.id, &vp.id).await.unwrap());

    // Final cleanup check on soft-deletable folder
    assert!(repo::delete_library_folder(pool, &ws.id, "canvas", &canvas_folder.id)
        .await
        .unwrap());
}
