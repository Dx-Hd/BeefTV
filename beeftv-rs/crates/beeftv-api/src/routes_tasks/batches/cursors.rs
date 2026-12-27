//! Short-lived read hints only. Even a cache hit must read the owned batch and
//! task versions from SQLite. No prompts, credentials, results or permissions.
use super::{AppState, HashMap, Link};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

type Versions = HashMap<String, String>;
const MAX_CURSORS: usize = 64;
const MAX_VERSIONS: usize = 4096;
const LIFETIME: Duration = Duration::from_secs(60);

struct Cursor {
    key: String,
    directory: PathBuf,
    owner: String,
    batch: String,
    project: String,
    versions: Arc<Versions>,
    expires: Instant,
}

static CACHE: Mutex<VecDeque<Cursor>> = Mutex::new(VecDeque::new());

fn locked() -> std::sync::MutexGuard<'static, VecDeque<Cursor>> {
    let mut entries = CACHE.lock().unwrap_or_else(|err| err.into_inner());
    let now = Instant::now();
    entries.retain(|entry| entry.expires > now);
    entries
}

pub(super) fn read(
    state: &AppState,
    batch: &str,
    project: &str,
    key: &str,
) -> Option<Arc<Versions>> {
    locked()
        .iter()
        .rev()
        .find(|entry| {
            entry.key == key
                && entry.batch == batch
                && entry.project == project
                && entry.owner == state.workspace_id
                && entry.directory == state.db.data_dir()
        })
        .map(|entry| entry.versions.clone())
}

pub(super) fn remember(
    state: &AppState,
    batch: &str,
    project: &str,
    links: &[Link],
) -> Option<String> {
    if links.is_empty()
        || links.len() > MAX_VERSIONS
        || links
            .iter()
            .any(|link| link.task_id.len() > 160 || link.updated_at.len() > 128)
    {
        return None;
    }
    let key = Uuid::new_v4().to_string();
    let versions = links
        .iter()
        .map(|link| (link.task_id.clone(), link.updated_at.clone()))
        .collect::<Versions>();
    let entry = Cursor {
        key: key.clone(),
        directory: state.db.data_dir().to_path_buf(),
        owner: state.workspace_id.clone(),
        batch: batch.to_owned(),
        project: project.to_owned(),
        versions: Arc::new(versions),
        expires: Instant::now() + LIFETIME,
    };
    let mut entries = locked();
    let mut total = entries.iter().map(|e| e.versions.len()).sum::<usize>() + links.len();
    while entries.len() >= MAX_CURSORS || total > MAX_VERSIONS {
        total -= entries.pop_front()?.versions.len();
    }
    entries.push_back(entry);
    Some(key)
}
