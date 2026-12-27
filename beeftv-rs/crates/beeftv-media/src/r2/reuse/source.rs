use super::{Key, LocalResourceStore, R2Error, ReferenceSource, Table, fingerprint};
use sha2::{Digest, Sha256};
use std::{
    fs::Metadata,
    sync::LazyLock,
    time::{Duration, SystemTime},
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};

const DIGEST_FOR: Duration = Duration::from_secs(300);

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

fn stamp(m: &Metadata) -> Option<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(Stamp {
        len: m.len(),
        modified: m.modified().ok()?,
        created: m.created().ok(),
        #[cfg(unix)]
        identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
    })
}

static HASHES: LazyLock<Table<(Stamp, String)>> = LazyLock::new(Table::new);

#[cfg(test)]
thread_local! { static HASH_BYTES:std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

pub(super) struct Local {
    pub file: File,
    pub digest: String,
    pub len: u64,
}

pub(in crate::r2) fn invalid() -> R2Error {
    R2Error::InvalidConfig("参考素材原件不可用或已变化".into())
}

async fn hash(file: &mut File, len: u64) -> Result<String, R2Error> {
    let mut hash = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut total = 0;
    loop {
        let n = file.read(&mut buf).await.map_err(|_| invalid())?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > len {
            return Err(invalid());
        }
        #[cfg(test)]
        HASH_BYTES.with(|count| count.set(count.get() + n as u64));
        hash.update(&buf[..n]);
    }
    if total != len {
        return Err(invalid());
    }
    file.rewind().await.map_err(|_| invalid())?;
    Ok(hex::encode(hash.finalize()))
}

pub(super) async fn open(
    store: &LocalResourceStore,
    root: &Key,
    src: &ReferenceSource<'_>,
) -> Result<Local, R2Error> {
    if src.owner.trim().is_empty() || src.resource_id.trim().is_empty() || src.size <= 0 {
        return Err(invalid());
    }
    let id = fingerprint(&[
        root,
        src.owner.as_bytes(),
        src.resource_id.as_bytes(),
        src.object_key.as_bytes(),
        src.etag.as_bytes(),
    ]);
    let _guard = HASHES.lock(&id).await;
    // A digest hit cannot authorize missing, linked or foreign files. Always
    // inspect the same open file descriptor that will be streamed on a miss.
    let lost = |_| {
        HASHES.rows.lock().unwrap().remove(&id);
        invalid()
    };
    store
        .check_owned_object(src.owner, src.object_key)
        .await
        .map_err(lost)?;
    let mut file = store
        .open_verified(src.object_key, src.size)
        .await
        .map_err(lost)?;
    let metadata = file.metadata().await.map_err(|_| invalid())?;
    let len = src.size as u64;
    if metadata.len() != len || !metadata.is_file() {
        return Err(invalid());
    }
    let before = stamp(&metadata);
    if let Some((old, digest)) = HASHES.get(&id)
        && Some(&old) == before.as_ref()
    {
        return Ok(Local { file, digest, len });
    }
    let digest = hash(&mut file, len).await?;
    if let Some(before) = before {
        if stamp(&file.metadata().await.map_err(|_| invalid())?) != Some(before.clone()) {
            return Err(invalid());
        }
        HASHES.put(id, (before, digest.clone()), DIGEST_FOR);
    }
    Ok(Local { file, digest, len })
}

#[cfg(test)]
#[tokio::test]
async fn same_verified_file_is_hashed_once_even_when_the_row_has_no_etag() {
    let dir = std::env::temp_dir().join(format!("beeftv-reuse-{}", uuid::Uuid::new_v4()));
    let store = LocalResourceStore::from_data_dir(&dir);
    let root = super::directory(store.root());
    let raw = vec![0x31; 256 * 1024 + 9];
    let saved = store
        .put_bytes("user", "source", None, Some("video/mp4"), &raw)
        .await
        .unwrap();
    let src = ReferenceSource {
        owner: "user",
        object_key: &saved.object_key,
        resource_id: "source",
        content_type: "video/mp4",
        size: saved.size,
        etag: "",
    };
    let start = HASH_BYTES.with(|n| n.get());
    for _ in 0..100 {
        let local = open(&store, &root, &src).await.unwrap();
        assert_eq!(local.digest, saved.etag.trim_matches('"'));
    }
    assert_eq!(HASH_BYTES.with(|n| n.get()) - start, raw.len() as u64);
    store.delete_object(&saved.object_key).await.unwrap();
    assert!(open(&store, &root, &src).await.is_err());
    tokio::fs::remove_dir_all(dir).await.unwrap();
}
