//! Bounded in-process evidence of a readable copy. Never retain a signed URL.
//! Both the source and the destination are checked again after a restart.
mod remote;
mod source;

use super::{R2Error, ReferenceStorageConfig, object_endpoint_url, resolve_read_url};
use crate::storage::LocalResourceStore;
use beeftv_providers::client::SafeHttpClient;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard};

type Key = [u8; 32];
const LIMIT: usize = 1024;
const VERIFIED_FOR: Duration = Duration::from_secs(30);

fn fingerprint(parts: &[&[u8]]) -> Key {
    let mut h = Sha256::new();
    for bytes in parts {
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    }
    h.finalize().into()
}

// Fixed stripes also bound lock memory on failures and cancelled requests. We
// never hold a source lock while waiting for the per-object transfer lock.
struct Table<T> {
    locks: [AsyncMutex<()>; 256],
    rows: Mutex<HashMap<Key, (Instant, T)>>,
}

impl<T: Clone> Table<T> {
    fn new() -> Self {
        Self {
            locks: [const { AsyncMutex::const_new(()) }; 256],
            rows: Mutex::new(HashMap::new()),
        }
    }
    async fn lock(&self, key: &Key) -> MutexGuard<'_, ()> {
        self.locks[usize::from(key[0])].lock().await
    }
    fn get(&self, key: &Key) -> Option<T> {
        let rows = self.rows.lock().unwrap();
        rows.get(key)
            .filter(|(expiry, _)| *expiry > Instant::now())
            .map(|(_, entry)| entry.clone())
    }
    fn put(&self, key: Key, item: T, ttl: Duration) {
        let mut rows = self.rows.lock().unwrap();
        if rows.len() >= LIMIT
            && !rows.contains_key(&key)
            && let Some(oldest) = rows.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| *k)
        {
            rows.remove(&oldest);
        }
        rows.insert(key, (Instant::now() + ttl, item));
    }
}

pub struct ReferenceSource<'a> {
    pub owner: &'a str,
    pub resource_id: &'a str,
    pub object_key: &'a str,
    pub content_type: &'a str,
    pub size: i64,
    pub etag: &'a str,
}

/// An upstream error makes only the generation of the copy used by that
/// request suspect. A late failure must not evict a subsequently repaired copy.
#[derive(Clone)]
pub struct ReferenceLease(Arc<AtomicBool>);

impl ReferenceLease {
    pub fn invalidate(&self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
struct Receipt {
    root: Key,
    credentials: Key,
    evidence: Evidence,
}
#[derive(Clone)]
enum Evidence {
    Verified(ReferenceLease),
    FailedAt(Instant),
}
static COPIES: LazyLock<Table<Receipt>> = LazyLock::new(Table::new);

#[cfg(test)]
pub(super) fn expire(url: &url::Url) {
    let key = object(url);
    COPIES.rows.lock().unwrap().get_mut(&key).unwrap().0 = Instant::now();
}

#[cfg(test)]
#[test]
fn bounded_tables_do_not_extend_expiry_on_reads() {
    let table = Table::<u64>::new();
    let key = fingerprint(&[b"first"]);
    table.put(key, 0, Duration::ZERO);
    assert_eq!(table.get(&key), None);
    for n in 1..=LIMIT as u64 {
        let id = fingerprint(&[&n.to_le_bytes()]);
        table.put(id, n, VERIFIED_FOR);
        let before = table.rows.lock().unwrap()[&id].0;
        assert_eq!(table.get(&id), Some(n));
        assert_eq!(table.rows.lock().unwrap()[&id].0, before);
    }
    let rows = table.rows.lock().unwrap();
    assert_eq!(rows.len(), LIMIT);
    assert!(!rows.contains_key(&key));
}

fn directory(root: &Path) -> Key {
    fingerprint(&[root.as_os_str().as_encoded_bytes()])
}

pub(super) fn config_changed(data_dir: &Path) {
    let root = directory(&data_dir.join("resources"));
    COPIES
        .rows
        .lock()
        .unwrap()
        .retain(|_, (_, entry)| entry.root != root);
}

fn object(url: &url::Url) -> Key {
    fingerprint(&[url.as_str().as_bytes()])
}

pub(super) async fn before_delete(url: &url::Url) -> MutexGuard<'static, ()> {
    let key = object(url);
    let guard = COPIES.lock(&key).await;
    COPIES.rows.lock().unwrap().remove(&key);
    guard
}

pub async fn prepare_reference(
    client: &SafeHttpClient,
    cfg: &ReferenceStorageConfig,
    store: &LocalResourceStore,
    src: ReferenceSource<'_>,
) -> Result<(String, ReferenceLease), R2Error> {
    if !cfg.enabled {
        return Err(R2Error::Disabled);
    }
    cfg.validate()?;
    let started = Instant::now();
    let root = directory(store.root());
    let local = source::open(store, &root, &src).await?;
    // This namespace is opaque to the provider. Credentials themselves never
    // enter the path, object metadata or cache.
    let namespace = fingerprint(&[
        b"reference-v2",
        &root,
        src.owner.as_bytes(),
        src.content_type.as_bytes(),
        cfg.endpoint.trim_end_matches('/').as_bytes(),
        cfg.bucket.as_bytes(),
        cfg.region.as_bytes(),
        cfg.access_key_id.as_bytes(),
        cfg.public_base_url.trim_end_matches('/').as_bytes(),
    ]);
    let key = format!(
        "beeftv/references/{}/{}",
        hex::encode(namespace),
        local.digest
    );
    let destination = object(&object_endpoint_url(cfg, &key)?);
    let credentials = fingerprint(&[
        cfg.access_key_id.as_bytes(),
        cfg.secret_access_key.as_bytes(),
    ]);
    let _guard = COPIES.lock(&destination).await;
    if let Some(receipt) = COPIES.get(&destination)
        && receipt.credentials == credentials
    {
        match receipt.evidence {
            Evidence::Verified(lease) if lease.0.load(Ordering::Acquire) => {
                return Ok((resolve_read_url(cfg, &key)?, lease));
            }
            // Concurrent waiters share a failed attempt too. A new request
            // after that attempt may probe again immediately.
            Evidence::FailedAt(t) if started <= t => return Err(super::reference::unreadable()),
            _ => {}
        }
    }

    if let Err(err) = remote::ensure(client, cfg, &key, local, src.content_type).await {
        COPIES.put(
            destination,
            Receipt {
                root,
                credentials,
                evidence: Evidence::FailedAt(Instant::now()),
            },
            VERIFIED_FOR,
        );
        return Err(err);
    }
    let url = resolve_read_url(cfg, &key)?;
    let lease = ReferenceLease(Arc::new(AtomicBool::new(true)));
    COPIES.put(
        destination,
        Receipt {
            root,
            credentials,
            evidence: Evidence::Verified(lease.clone()),
        },
        VERIFIED_FOR,
    );
    Ok((url, lease))
}
