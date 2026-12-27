//! 通知只用于唤醒调度器和等待中的画布，执行权限、步骤与回执一律从库中确认。
use super::AppState;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak, atomic::AtomicBool},
};
use tokio::sync::{Notify, broadcast};

#[derive(Default)]
pub(super) struct Gate {
    pub serial: tokio::sync::Mutex<()>,
    pub command: Notify,
    pub queued: AtomicBool,
}

fn scope(s: &AppState) -> String {
    beeftv_core::password::sha256_hex(&format!("{:?}/{}", s.db.data_dir(), s.workspace_id))
}

type Gates = HashMap<(String, String), Weak<Gate>>;
pub(super) fn gate(s: &AppState, id: &str) -> Arc<Gate> {
    static GATES: OnceLock<Mutex<Gates>> = OnceLock::new();
    let mut gates = GATES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    gates.retain(|_, v| v.strong_count() > 0);
    let key = (scope(s), id.to_owned());
    if let Some(active) = gates.get(&key).and_then(Weak::upgrade) {
        return active;
    }
    let active = Arc::new(Gate::default());
    gates.insert(key, Arc::downgrade(&active));
    active
}

type Change = (String, String);
fn channel() -> &'static broadcast::Sender<Change> {
    static CHANGES: OnceLock<broadcast::Sender<Change>> = OnceLock::new();
    CHANGES.get_or_init(|| broadcast::channel(512).0)
}

pub(super) fn announce(s: &AppState, id: &str) {
    let _ = channel().send((scope(s), id.to_owned()));
}

pub(crate) struct Subscription {
    scope: String,
    receiver: broadcast::Receiver<Change>,
}

impl Subscription {
    pub(crate) fn new(s: &AppState) -> Self {
        Self {
            scope: scope(s),
            receiver: channel().subscribe(),
        }
    }
    pub(crate) async fn wait(&mut self, watched: &HashMap<String, u64>) {
        loop {
            match self.receiver.recv().await {
                Ok((owner, id)) if owner == self.scope && watched.contains_key(&id) => return,
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }
}
