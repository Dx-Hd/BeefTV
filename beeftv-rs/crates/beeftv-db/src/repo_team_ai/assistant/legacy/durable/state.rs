use super::{Scope, delta, error};
use crate::DbError;
use serde_json::{Value, json};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{path::Path, time::Duration};

const MAX_BYTES: i64 = 32 * 1024 * 1024;
const MAX_DELTAS: usize = 64;

pub(super) async fn load(path: &Path, scope: &Scope<'_>) -> Result<Value, DbError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false)
        .immutable(true)
        .pragma("query_only", "ON")
        .pragma("trusted_schema", "OFF")
        .pragma("temp_store", "MEMORY")
        .busy_timeout(Duration::from_millis(500));
    // The hashed path and UUID add over 160 bytes to the data directory.
    #[cfg(windows)]
    let options = options.vfs("win32-longpath");
    let mut db = SqliteConnection::connect_with(&options)
        .await
        .map_err(|_| error())?;
    // Only the SDK's two ordinary tables participate. Reject views and
    // virtual tables before resolving either name in a content query.
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema
        WHERE name IN ('documents','document_revisions')
          AND type='table' AND upper(sql) LIKE 'CREATE TABLE %'",
    )
    .fetch_one(&mut db)
    .await
    .map_err(|_| error())?;
    if count != 2 {
        return Err(error());
    }
    let (id, created) = host_document(&mut db).await?;
    let value = materialize(&mut db, scope, id, created).await?;
    db.close().await.map_err(|_| error())?;
    Ok(value)
}

async fn host_document(db: &mut SqliteConnection) -> Result<(i64, i64), DbError> {
    // pi-durable 1.5 indexes kind and key_value as JSON-encoded strings.
    let rows: Vec<(i64, i64, Option<String>)> = sqlx::query_as(
        r#"SELECT id,created_at,
        CASE WHEN length(CAST(record AS BLOB))<=65536 THEN record END
        FROM documents WHERE kind='"beeftv.host"' AND family=0 AND key_value='""'
        AND scope_kind='session' AND owner_id=0 AND retired_at IS NULL LIMIT 2"#,
    )
    .fetch_all(db)
    .await
    .map_err(|_| error())?;
    let [(id, created, Some(raw))] = rows.as_slice() else {
        return Err(error());
    };
    let doc: Value = serde_json::from_str(raw).map_err(|_| error())?;
    if *id < 0
        || *created < 0
        || doc["id"] != *id
        || doc["kind"] != "beeftv.host"
        || doc["scope"] != json!({"kind":"session"})
        || doc["createdAt"] != *created
        || doc.get("retiredAt").is_some()
        || doc.get("key").is_some()
    {
        return Err(error());
    }
    Ok((*id, *created))
}

async fn materialize(
    db: &mut SqliteConnection,
    scope: &Scope<'_>,
    id: i64,
    created: i64,
) -> Result<Value, DbError> {
    // A revision sequence is session-wide. Unrelated SDK records create gaps.
    let rows: Vec<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT seq,kind,version,length(CAST(content AS BLOB))
        FROM document_revisions WHERE document_id=? AND seq>=(
            SELECT max(seq) FROM document_revisions WHERE document_id=? AND kind='base')
        ORDER BY seq LIMIT ?",
    )
    .bind(id)
    .bind(id)
    .bind(MAX_DELTAS as i64 + 2)
    .fetch_all(&mut *db)
    .await
    .map_err(|_| error())?;
    if rows.is_empty() || rows.len() > MAX_DELTAS + 1 {
        return Err(error());
    }
    let mut remaining = MAX_BYTES;
    let mut work = 64 * 1024 * 1024;
    let mut previous = -1;
    let mut state = Value::Null;
    for (seq, kind, version, len) in rows {
        let first = previous == -1;
        if version != 1
            || seq <= previous
            || seq < created
            || len <= 0
            || len > remaining
            || kind != if first { "base" } else { "delta" }
        {
            return Err(error());
        }
        remaining -= len;
        previous = seq;
        let raw: String = sqlx::query_scalar(
            "SELECT content FROM document_revisions
            WHERE document_id=? AND seq=? AND length(CAST(content AS BLOB))=?",
        )
        .bind(id)
        .bind(seq)
        .bind(len)
        .fetch_one(&mut *db)
        .await
        .map_err(|_| error())?;
        let item: Value = serde_json::from_str(&raw).map_err(|_| error())?;
        if first {
            state = item;
        } else {
            delta::apply(&mut state, item, &mut work).ok_or_else(error)?;
        }
        // The first, unbound SDK value is a blank host document. It must
        // acquire both identifiers before any turn data can appear.
        if !(scope.matches(&state)
            || first
                && state["version"] == super::FORMAT
                && state["canvasId"] == ""
                && state["sessionId"] == ""
                && state["turns"] == json!([])
                && state.get("active") == Some(&Value::Null))
        {
            return Err(error());
        }
    }
    if !scope.matches(&state) {
        return Err(error());
    }
    Ok(state)
}
