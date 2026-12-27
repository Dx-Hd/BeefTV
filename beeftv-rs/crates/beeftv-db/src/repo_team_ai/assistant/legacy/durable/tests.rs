use super::*;
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{fs, path::PathBuf};

// Scope/record/sequence correspond to pi-durable 1.5.0's NodeSqliteDatabase
// after document.create followed by document.change in a single commit.
const SID: &str = "durable:cc32f136-485e-4ce2-b063-e10b087c54dd";
const CANVAS: &str = "canvas-r18";
const DIR: &str = "team-assistant-v1/501a8132a69d1a6d2015dded2b6841753da4f920e9534ca8333e30487b4d1e1f/sessions/b1157d4044d9277a450eaab3/durable";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn file(&self, ext: &str) -> PathBuf {
        self.0
            .join(DIR)
            .join(&SID["durable:".len()..])
            .with_extension(ext)
    }
    async fn load(&self) -> Result<Option<Vec<Value>>, DbError> {
        history(&self.0, "team-r18", "member-r18", CANVAS, SID).await
    }
    async fn writer(&self) -> SqliteConnection {
        let options = SqliteConnectOptions::new()
            .filename(self.file("sqlite"))
            .create_if_missing(true);
        #[cfg(windows)]
        let options = options.vfs("win32-longpath");
        SqliteConnection::connect_with(&options).await.unwrap()
    }
    async fn new() -> Self {
        let mut f =
            Self(std::env::temp_dir().join(format!("team-durable-{}", uuid::Uuid::new_v4())));
        fs::create_dir_all(f.0.join(DIR)).unwrap();
        f.0 = fs::canonicalize(&f.0).unwrap();
        assert!(f.load().await.unwrap().is_none());
        fs::write(f.file("json"),json!({"version":"1.0.4","canvasId":CANVAS,"sessionId":SID,"createdAt":"2026-01-01T00:00:00.000Z"}).to_string()).unwrap();
        let mut db = f.writer().await;
        for sql in [
            "PRAGMA journal_mode=WAL",
            "CREATE TABLE documents (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, family INTEGER NOT NULL, key_value TEXT NOT NULL, scope_kind TEXT NOT NULL, owner_id INTEGER NOT NULL, created_at INTEGER NOT NULL, retired_at INTEGER,record TEXT NOT NULL) STRICT",
            "CREATE TABLE document_revisions (document_id INTEGER NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL,version INTEGER NOT NULL,content TEXT NOT NULL,PRIMARY KEY(document_id,seq)) STRICT",
            r#"INSERT INTO documents VALUES(2,'"beeftv.host"',0,'""','session',0,1,NULL,'{"id":2,"kind":"beeftv.host","scope":{"kind":"session"},"createdAt":1}')"#,
            r#"INSERT INTO documents VALUES(3,'"beeftv.host"',0,'""','task',1,1,NULL,'{}')"#,
        ] {
            sqlx::query(sql).execute(&mut db).await.unwrap();
        }
        let base =
            json!({"version":"1.0.4","canvasId":CANVAS,"sessionId":SID,"active":null,"turns":[]});
        let active = json!({"turnId":"a".repeat(48),"requestId":"req-1","createdAt":"2026-01-01T00:00:00.000Z","userText":"original"});
        revision(&mut db, 1, "base", base).await;
        revision(
            &mut db,
            2,
            "delta",
            json!([
                ["s", ["active"], active],
                ["a", ["active", "userText"], "!"]
            ]),
        )
        .await;
        db.close().await.unwrap();
        f
    }
}

async fn revision(db: &mut SqliteConnection, seq: i64, kind: &str, v: Value) {
    sqlx::query("INSERT INTO document_revisions VALUES(2,?,?,1,?)")
        .bind(seq)
        .bind(kind)
        .bind(v.to_string())
        .execute(db)
        .await
        .unwrap();
}

fn turn(id: &str) -> Value {
    json!({"turnId":id.repeat(48),"requestId":format!("req-{id}"),"sessionId":SID,"status":"done",
        "createdAt":"2026-02-10T12:30:00.000Z","userText":"初稿","reply":"回复",
        "toolCalls":[{"arguments":"private_raw"}],"modelCalls":[{"quote":"private_raw"}],
        "reasoning":["private_raw"],"content":"private_raw","error":null,"cancelled":false})
}

#[tokio::test]
async fn sdk_session_is_immutable_and_an_active_turn_is_interrupted() {
    let f = Fixture::new().await;
    let old = fs::read(f.file("sqlite")).unwrap();
    let rows = f.load().await.unwrap().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["userText"], "original!");
    assert_eq!(rows[0]["turnId"], "a".repeat(48));
    assert_eq!(rows[0]["sessionId"], SID);
    assert_eq!(rows[0]["requestId"], "req-1");
    assert_eq!(rows[0]["status"], "interrupted");
    assert_eq!(rows[0]["errorReason"], "turn_interrupted");
    assert_eq!(fs::read(f.file("sqlite")).unwrap(), old);
    assert_eq!(fs::read_dir(f.0.join(DIR)).unwrap().count(), 2);
    for (team, member, canvas) in [
        ("team-r18", "other", CANVAS),
        ("other", "member-r18", CANVAS),
        ("team-r18", "member-r18", "other"),
    ] {
        assert!(
            history(&f.0, team, member, canvas, SID)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        history(&f.0, "team-r18", "member-r18", CANVAS, "durable:../bad")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn newest_host_base_and_sparse_tail_return_public_turns_only() {
    let f = Fixture::new().await;
    let mut db = f.writer().await;
    let mut failed = turn("b");
    failed["userText"] = json!("Authorization: Bearer private_raw");
    failed["reply"] = json!("https://example.test/asset?sig=private_raw");
    failed["error"] = json!("private_raw");
    let mut cancelled = turn("c");
    cancelled["cancelled"] = json!(true);
    let v = json!({"version":"1.0.4","canvasId":CANVAS,"sessionId":SID,"active":null,
        "turns":[turn("a"),failed],"raw":"private_raw"});
    revision(&mut db, 7, "base", v).await;
    revision(
        &mut db,
        10,
        "delta",
        json!([
            ["p", ["turns"], 2, 0, [cancelled]],
            ["m", ["turns"], [1, 0, 2]],
            ["s", ["turns", 1, "userText"], "🎬修订"],
            ["t", ["turns", 1, "userText"], 2],
            ["a", ["turns", 1, "reply"], "内容"],
            ["d", ["raw"]]
        ]),
    )
    .await;
    db.close().await.unwrap();
    let rows = f.load().await.unwrap().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["status"], "failed");
    assert_eq!(rows[1]["userText"], "修订");
    assert_eq!(rows[1]["reply"], "回复内容");
    assert_eq!(rows[1]["createdAt"], "2026-02-10T12:30:00.000Z");
    assert_eq!(rows[2]["status"], "cancelled");
    assert_eq!(rows[2]["cancelled"], true);
    let output = serde_json::to_string(&rows).unwrap();
    for private in [
        "private_raw",
        "toolCalls",
        "modelCalls",
        "reasoning",
        "quote",
        "content",
        "original!",
    ] {
        assert!(!output.contains(private));
    }
}

#[tokio::test]
async fn conflicting_docs_or_broken_deltas_are_never_partially_replayed() {
    let f = Fixture::new().await;
    for op in [
        json!(["s", ["active", "memberId"], "someone-else"]),
        json!(["s", ["active", "sessionId"], "someone-else"]),
        json!(["s", ["active", "requestId"], "bad\nrequest"]),
        json!(["s", ["sessionId"], "other"]),
        json!(["s", ["version"], "9.9.9"]),
        json!(["m", ["turns"], [0, 0]]),
        json!(["s", ["turns", 99999999], {}]),
        json!(["s", ["__proto__"], {}]),
        json!(["unknown", []]),
    ] {
        let mut db = f.writer().await;
        sqlx::query("DELETE FROM document_revisions WHERE seq>2")
            .execute(&mut db)
            .await
            .unwrap();
        revision(&mut db, 3, "delta", json!([op])).await;
        db.close().await.unwrap();
        assert!(matches!(f.load().await, Err(DbError::Conflict(_))));
    }
    let mut db = f.writer().await;
    revision(
        &mut db,
        4,
        "base",
        json!({"version":"1.0.4","canvasId":CANVAS,"sessionId":SID,"active":null,"turns":[]}),
    )
    .await;
    revision(&mut db,6,"delta",json!([["r",{"version":"1.0.4","canvasId":CANVAS,"sessionId":SID,"active":null,"turns":[turn("a")]}]])).await;
    db.close().await.unwrap();
    assert_eq!(f.load().await.unwrap().unwrap()[0]["userText"], "初稿");
    let mut db = f.writer().await;
    sqlx::query("UPDATE documents SET owner_id=1 WHERE id=2")
        .execute(&mut db)
        .await
        .unwrap();
    db.close().await.unwrap();
    assert!(matches!(f.load().await, Err(DbError::Conflict(_))));
}

#[tokio::test]
async fn refuse_dirty_backup_mismatched_manifest_and_missing_store() {
    let f = Fixture::new().await;
    fs::write(f.file("sqlite-wal"), b"uncheckpointed").unwrap();
    assert!(matches!(f.load().await, Err(DbError::Conflict(_))));
    assert_eq!(fs::read(f.file("sqlite-wal")).unwrap(), b"uncheckpointed");
    fs::remove_file(f.file("sqlite-wal")).unwrap();
    fs::write(
        f.file("json"),
        json!({"version":"1.0.4","canvasId":"other","sessionId":SID}).to_string(),
    )
    .unwrap();
    assert!(matches!(f.load().await, Err(DbError::Conflict(_))));
    fs::remove_file(f.file("sqlite")).unwrap();
    assert!(matches!(f.load().await, Err(DbError::Conflict(_))));
}

#[cfg(unix)]
#[tokio::test]
async fn reject_symlinks_in_legacy_paths() {
    let f = Fixture::new().await;
    let dir = f.0.join(DIR);
    let other = f.0.join("other");
    fs::rename(&dir, &other).unwrap();
    std::os::unix::fs::symlink(other, dir).unwrap();
    assert!(matches!(f.load().await, Err(DbError::Conflict(_))));
}
