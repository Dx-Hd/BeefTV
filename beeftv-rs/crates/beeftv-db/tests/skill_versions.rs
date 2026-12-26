use beeftv_db::{
    Database, DbConfig,
    repo_skill_context::{Pin, package},
    repo_skills::{self as skills, Read, State},
};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::PathBuf};
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        for _ in 0..10 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
}

#[tokio::test]
async fn go_v59_installed_bundle_legacy_markdown_and_disabled_import_survive_reopens() {
    let dir = Dir(std::env::temp_dir().join(format!("skills-v59-{}", Uuid::new_v4())));
    let config = DbConfig::from_data_dir(&dir.0);
    let db = Database::open(&config).await.unwrap();
    sqlx::raw_sql(include_str!("fixtures/go_v59_schema.sql"))
        .execute(db.pool())
        .await
        .unwrap();
    let entry = "# 机位\n\n先看画面。";
    let digest = hex::encode(Sha256::digest(format!("SKILL.md\0{entry}\0")));
    let zip = dir.0.join("skill-packages").join("go-skill");
    fs::create_dir_all(&zip).unwrap();
    let mut writer = ZipWriter::new(fs::File::create_new(zip.join("go-version.zip")).unwrap());
    writer
        .start_file("SKILL.md", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(entry.as_bytes()).unwrap();
    drop(writer.finish().unwrap());
    sqlx::query("INSERT INTO skills(id,owner_id,name,instruction,description,version_label,current_version_id,content_hash,file_count,total_bytes,status,source_type,source,is_private,showcase_media_json,created_at,updated_at)
    VALUES('go-skill','owner','机位',?,'镜头','首版','go-version',?,1,?,1,'market',1,1,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")
    .bind(entry).bind(&digest).bind(entry.len() as i64).bind(r#"[{"type":"image","showcase_url":"https://example.org/1.png"}]"#)
    .execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO skill_versions(id,skill_id,version_label,content_hash,entry_path,package_key,file_count,total_bytes,source_commit,market_release_json,created_at)
    VALUES('go-version','go-skill','首版',?,'SKILL.md','go-skill/go-version.zip',1,?,'go-commit',?,CURRENT_TIMESTAMP)")
    .bind(&digest).bind(entry.len() as i64).bind(r#"{"author":"署名","name":"机位","description":"镜头"}"#).execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO skill_files(id,skill_version_id,path,kind,mime_type,size,sha256) VALUES ('file','go-version','SKILL.md','markdown','text/markdown',?,?)")
        .bind(entry.len() as i64).bind(hex::encode(Sha256::digest(entry))).execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO skills(id,owner_id,name,instruction,status,source_type,source,is_private) VALUES
        ('legacy','owner','机位','最初的指令',1,'local',0,1),
        ('external','owner','旧目录','本机旧脚本',1,'local',3,1),
        ('retired','owner','外部已退场','旧版',0,'local',0,1),
        ('plugin','owner','插件','来自插件',1,'plugin',3,1)")
        .execute(db.pool()).await.unwrap();
    sqlx::query(
        "INSERT INTO user_skill_states(id,user_id,skill_id,added,liked,installed_version_id)
        VALUES ('state1','owner','go-skill',1,1,'go-version'),('state2','owner','legacy',0,1,'')",
    )
    .execute(db.pool())
    .await
    .unwrap();
    db.ensure_core_tables().await.unwrap();
    let old = skills::get(&db, "owner", "legacy").await.unwrap();
    assert_eq!(old["isAdded"], false);
    assert_eq!(old["isLike"], true);
    assert_eq!(old["sourceType"], "markdown");
    let pin = Pin::parse(&old).unwrap();
    db.pool().close().await;
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    assert_eq!(db.schema_status().await.unwrap().current, 59);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM skill_versions")
            .fetch_one(db.pool())
            .await
            .unwrap(),
        2
    );
    let go = skills::get(&db, "owner", "go-skill").await.unwrap();
    assert_eq!(go["effectiveUser"]["name"], "署名");
    assert_eq!(
        go["showcaseMedia"][0]["showcaseUrl"],
        "https://example.org/1.png"
    );
    assert_eq!(go["versionId"], "go-version");
    assert_eq!(go["contentHash"], digest);
    let (data, _) = skills::read(&db, "owner", "go-skill", Read::Bundle)
        .await
        .unwrap();
    assert_eq!(data.contents["SKILL.md"], entry.as_bytes());
    assert!(skills::get(&db, "stranger", "go-skill").await.is_err());
    assert!(
        skills::set_state(&db, "stranger", "go-skill", State::Added(true))
            .await
            .is_err()
    );
    let turned_on = skills::set_state(&db, "owner", "legacy", State::Added(true))
        .await
        .unwrap();
    assert_eq!(turned_on["versionId"], pin.version_id);
    {
        let mut db_conn = db.pool().acquire().await.unwrap();
        let selected = package::resolve(&mut db_conn, db.data_dir(), "owner", &pin, "", false)
            .await
            .unwrap();
        assert_eq!(selected.entry, "最初的指令");
    }
    assert!(skills::get(&db, "owner", "retired").await.is_err());
    assert!(skills::get(&db, "owner", "external").await.is_err());
    sqlx::query("DELETE FROM skill_versions WHERE id=?")
        .bind(&pin.version_id)
        .execute(db.pool())
        .await
        .unwrap();
    skills::migrate(&db).await.unwrap();
    let repaired = skills::get(&db, "owner", "legacy").await.unwrap();
    assert_ne!(repaired["versionId"], pin.version_id);
    assert_eq!(repaired["contentHash"], pin.content_hash);
    assert!(
        skills::read(&db, "owner", "legacy", Read::Manifest)
            .await
            .is_ok()
    );
    assert!(
        skills::get(&db, "owner", "plugin").await.unwrap()["versionId"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    db.pool().close().await;
}

#[tokio::test]
async fn embedded_catalog_contains_auxiliary_files_and_never_revives_prior_choices() {
    let dir = Dir(std::env::temp_dir().join(format!("skills-seed-{}", Uuid::new_v4())));
    let config = DbConfig::from_data_dir(&dir.0);
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    skills::seed(&db, "owner").await.unwrap();
    let catalog = skills::list(&db, "owner", Default::default(), false)
        .await
        .unwrap();
    assert_eq!(catalog["totalCount"], 36);
    let active = skills::list(&db, "owner", Default::default(), true)
        .await
        .unwrap();
    assert_eq!(active["skills"].as_array().unwrap().len(), 3);
    let first = "novel-to-manju-agent";
    let (bundle, _) = skills::read(&db, "owner", first, Read::Bundle)
        .await
        .unwrap();
    assert!(bundle.files.len() > 2);
    assert!(bundle.contents.contains_key("使用说明.md"));
    let version = bundle.pin.version_id;
    skills::set_state(&db, "owner", first, State::Added(false))
        .await
        .unwrap();
    sqlx::query("UPDATE skills SET name='人工名称' WHERE id=?")
        .bind(first)
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE skills SET status=0 WHERE id='seedance-clip-writer'")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM skills WHERE id='ai-drama-reference-art'")
        .execute(db.pool())
        .await
        .unwrap();
    db.pool().close().await;
    let db = Database::open(&config).await.unwrap();
    db.ensure_core_tables().await.unwrap();
    skills::seed(&db, "owner").await.unwrap();
    let reload = skills::get(&db, "owner", first).await.unwrap();
    assert_eq!(reload["versionId"], version);
    assert_eq!(reload["skillName"], "人工名称");
    assert_eq!(reload["isAdded"], false);
    assert_eq!(
        skills::list(&db, "owner", Default::default(), false)
            .await
            .unwrap()["totalCount"],
        34
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM skill_versions")
            .fetch_one(db.pool())
            .await
            .unwrap(),
        36
    );
    fs::remove_file(package::archive_path(&dir.0, first, &version, false).unwrap()).unwrap();
    skills::seed(&db, "owner").await.unwrap();
    let restored = skills::get(&db, "owner", first).await.unwrap();
    assert_ne!(restored["versionId"], version);
    assert_eq!(restored["skillName"], "人工名称");
    assert_eq!(restored["isAdded"], false);
    assert_eq!(restored["contentHash"], reload["contentHash"]);
    assert!(
        skills::read(&db, "owner", first, Read::Bundle)
            .await
            .is_ok()
    );
    db.pool().close().await;
}

#[tokio::test]
async fn failed_write_rolls_back_installed_version_and_discards_staged_zip() {
    let dir = Dir(std::env::temp_dir().join(format!("skills-abort-{}", Uuid::new_v4())));
    let db = Database::open(&DbConfig::from_data_dir(&dir.0))
        .await
        .unwrap();
    db.ensure_core_tables().await.unwrap();
    let meta = || skills::Metadata {
        name: "分镜".into(),
        description: "节奏".into(),
        tag: "drama".into(),
        ..Default::default()
    };
    let skill = skills::install(
        &db,
        "owner",
        meta(),
        skills::Source {
            kind: "markdown".into(),
            ..Default::default()
        },
        "1",
        skills::Files::from([("SKILL.md".into(), b"Original".to_vec())]),
    )
    .await
    .unwrap();
    let pin = Pin::parse(&skill).unwrap();
    let folder = dir.0.join("skill-packages").join(&pin.skill_id);
    sqlx::query("CREATE TRIGGER reject_activation BEFORE UPDATE OF installed_version_id ON user_skill_states
                 BEGIN SELECT RAISE(ABORT,'simulated failed transaction'); END").execute(db.pool()).await.unwrap();
    assert!(
        skills::edit(
            &db,
            "owner",
            &pin.skill_id,
            meta(),
            Some(("Bad write".into(), "2".into()))
        )
        .await
        .is_err()
    );
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    let (kept, _) = skills::read(&db, "owner", &pin.skill_id, Read::Bundle)
        .await
        .unwrap();
    assert!(kept.pin.same(&pin));
    assert_eq!(kept.entry, "Original");
    assert_eq!(
        skills::versions(&db, "owner", &pin.skill_id).await.unwrap()["versions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    db.pool().close().await;
}
