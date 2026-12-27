use super::{Scope, error};
use crate::DbError;
use std::{
    fs::{self, Metadata},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

const MANIFEST_LIMIT: u64 = 64 * 1024;

fn regular(path: &Path, directory: bool) -> Result<Option<Metadata>, DbError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(error()),
    };
    if meta.file_type().is_symlink()
        || (if directory {
            !meta.is_dir()
        } else {
            !meta.is_file()
        })
    {
        return Err(error());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(error());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !directory && meta.nlink() != 1 {
            return Err(error());
        }
    }
    Ok(Some(meta))
}

#[derive(PartialEq)]
pub(super) struct Snapshot {
    pub db: PathBuf,
    stamp: (u64, SystemTime),
    manifest: Vec<u8>,
}

pub(super) fn snapshot(data_dir: &Path, scope: &Scope<'_>) -> Result<Option<Snapshot>, DbError> {
    if data_dir == Path::new(":memory:") || regular(data_dir, true)?.is_none() {
        return Ok(None);
    }
    let mut dir = fs::canonicalize(data_dir).map_err(|_| error())?;
    for name in [
        "team-assistant-v1",
        &scope.key,
        "sessions",
        &scope.canvas_key,
        "durable",
    ] {
        dir.push(name);
        if regular(&dir, true)?.is_none() {
            return Ok(None);
        }
    }
    let uuid = scope.sid.strip_prefix("durable:").ok_or_else(error)?;
    let manifest = dir.join(format!("{uuid}.json"));
    let db = dir.join(format!("{uuid}.sqlite"));
    let meta = match (regular(&manifest, false)?, regular(&db, false)?) {
        (None, None) => return Ok(None),
        (Some(manifest), Some(db)) if manifest.len() <= MANIFEST_LIMIT && db.len() > 0 => db,
        _ => return Err(error()),
    };
    if fs::canonicalize(&db).map_err(|_| error())? != db
        || fs::canonicalize(&manifest).map_err(|_| error())? != manifest
    {
        return Err(error());
    }
    // Immutable SQLite must see a checkpointed copy. Never let SQLite create
    // shared-memory state or ignore newer committed replies in a live WAL.
    for suffix in ["wal", "journal", "shm"] {
        let other = dir.join(format!("{uuid}.sqlite-{suffix}"));
        if regular(&other, false)?.is_some_and(|m| suffix != "shm" && m.len() != 0) {
            return Err(DbError::Conflict(
                "旧版助手数据库尚未完成写入，请使用关闭旧版服务后的完整备份".into(),
            ));
        }
    }
    let mut bytes = vec![];
    fs::File::open(manifest)
        .and_then(|f| f.take(MANIFEST_LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|_| error())?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(error());
    }
    let info = serde_json::from_slice(&bytes).map_err(|_| error())?;
    if !scope.matches(&info) {
        return Err(error());
    }
    Ok(Some(Snapshot {
        db,
        stamp: (meta.len(), meta.modified().map_err(|_| error())?),
        manifest: bytes,
    }))
}
