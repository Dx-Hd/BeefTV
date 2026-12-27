//! 任务队列、并发名额、运行状态与关闭通知。业务执行和恢复策略分别在上层和 recovery 中。
use super::*;
use std::{collections::HashMap, sync::atomic::AtomicUsize};
use tokio::sync::{AcquireError, Notify, OwnedSemaphorePermit, RwLock, Semaphore, broadcast};

#[derive(Clone)]
pub struct TaskWorkerHandle {
    active: Arc<AtomicUsize>,
    dispatch: tokio::task::AbortHandle,
    cancellation_loop: tokio::task::AbortHandle,
    ark: Option<ark::Host>,
    notify: Arc<Notify>,
    cancellation_notify: Arc<Notify>,
    completions: broadcast::Sender<String>,
    cancellations: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
    shutdown_tx: watch::Sender<bool>,
    pub(super) permits: Arc<Semaphore>,
    active_limit: usize,
}

struct ClaimedTask(Arc<AtomicUsize>);

impl Drop for ClaimedTask {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl TaskWorkerHandle {
    pub fn is_running(&self) -> bool {
        !self.is_draining() && !self.dispatch.is_finished() && !self.cancellation_loop.is_finished()
    }

    pub fn is_draining(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// 当前工作区已认领但未结束的任务。其他工作区和空队列轮询不计入。
    pub fn active_tasks(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    /// 供画布安排批次。当前剩余许可会随其他账号变化，不能作为页面的固定上限。
    pub fn active_task_limit(&self) -> usize {
        self.active_limit
    }

    /// Notifications only wake consumers; always read the durable task state.
    pub fn subscribe_completions(&self) -> broadcast::Receiver<String> {
        self.completions.subscribe()
    }

    pub async fn local_step_permit(&self) -> Result<OwnedSemaphorePermit, AcquireError> {
        self.permits.clone().acquire_owned().await
    }

    pub fn ark_host(&self) -> Option<&ark::Host> {
        self.ark.as_ref()
    }
    pub fn spawn_peer_for_account(
        &self,
        db: Database,
        text_replay: TextReplayHub,
        storage: LocalResourceStore,
        plugin_registry: PluginRegistry,
        account_id: &str,
    ) -> Self {
        let ark = self
            .ark
            .as_ref()
            .and_then(|site| site.peer(&db, account_id));
        spawn_worker(
            db,
            text_replay,
            storage,
            plugin_registry,
            self.active_limit,
            Some(self.permits.clone()),
            ark,
        )
    }

    /// 不同账号拥有独立队列和取消信号，同一后端进程共用生成并发额度。
    pub fn spawn_peer(
        &self,
        db: Database,
        text_replay: TextReplayHub,
        storage: LocalResourceStore,
        plugin_registry: PluginRegistry,
    ) -> Self {
        spawn_worker(
            db,
            text_replay,
            storage,
            plugin_registry,
            self.active_limit,
            Some(self.permits.clone()),
            None,
        )
    }

    pub fn notify(&self) {
        self.notify.notify_one();
    }

    pub async fn cancel(&self, task_id: &str) {
        let guard = self.cancellations.read().await;
        if let Some(tx) = guard.get(task_id) {
            let _ = tx.send(true);
        }
        self.cancellation_notify.notify_one();
        let _ = self.completions.send(task_id.to_owned());
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.notify.notify_waiters();
    }
}

pub fn spawn_task_worker(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    concurrency: usize,
) -> TaskWorkerHandle {
    spawn_worker(
        db,
        text_replay,
        storage,
        plugin_registry,
        concurrency,
        None,
        None,
    )
}

pub fn spawn_hosted_task_worker(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    concurrency: usize,
) -> TaskWorkerHandle {
    let host = ark::Host::new(db.clone());
    spawn_worker(
        db,
        text_replay,
        storage,
        plugin_registry,
        concurrency,
        None,
        Some(host),
    )
}

fn spawn_worker(
    db: Database,
    text_replay: TextReplayHub,
    storage: LocalResourceStore,
    plugin_registry: PluginRegistry,
    concurrency: usize,
    shared: Option<Arc<Semaphore>>,
    ark: Option<ark::Host>,
) -> TaskWorkerHandle {
    let active_limit = concurrency.max(1);
    let permits = shared.unwrap_or_else(|| Arc::new(Semaphore::new(active_limit)));
    let notify = Arc::new(Notify::new());
    let cancellations: Arc<RwLock<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let active = Arc::new(AtomicUsize::new(0));
    let cancellation_notify = Arc::new(Notify::new());
    let cancellation_loop = tokio::spawn(cancellation::run(
        db.clone(),
        plugin_registry.clone(),
        cancellation_notify.clone(),
        shutdown_rx.clone(),
    ));
    let (queue, signals, slots, site, activity) = (
        notify.clone(),
        cancellations.clone(),
        permits.clone(),
        ark.clone(),
        active.clone(),
    );
    let (completions, _) = broadcast::channel(256);
    let finished = completions.clone();
    let dispatch = tokio::spawn(async move {
        let mut cleanup_deadline = tokio::time::Instant::now();
        if ark.is_some()
            && beeftv_db::repo_ark_private_assets::resume_reviews(db.pool())
                .await
                .is_err()
        {
            tracing::warn!("方舟素材审核记录恢复失败");
        }
        if let Ok(requeued) = repo::requeue_interrupted_tasks(db.pool()).await
            && requeued > 0
        {
            tracing::info!(requeued, "requeued interrupted running tasks on startup");
        }

        let http_client = match SafeHttpClient::from_env() {
            Ok(c) => Arc::new(c),
            Err(err) => {
                tracing::error!(%err, "failed to initialize safe outbound http client");
                return;
            }
        };

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            if cleanup_deadline <= tokio::time::Instant::now() {
                recovery::prune_expired(&db).await;
                if repo::prune_task_deltas(db.pool()).await.is_err() {
                    tracing::warn!("文本回放清理失败");
                }
                cleanup_deadline = tokio::time::Instant::now() + Duration::from_secs(6 * 3600);
            }

            let permit = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => break,
                permit = permits.clone().acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => break,
                }
            };

            match repo::claim_next_queued_task(db.pool()).await {
                Ok(Some(task)) => {
                    let completed = finished.clone();
                    let db_clone = db.clone();
                    let replay_clone = text_replay.clone();
                    let storage_clone = storage.clone();
                    let registry_clone = plugin_registry.clone();
                    let ark_clone = ark.clone();
                    let client_clone = Arc::clone(&http_client);
                    let cancel_map = Arc::clone(&cancellations);
                    let wake_queue = notify.clone();
                    let mut stopped = shutdown_rx.clone();
                    active.fetch_add(1, Ordering::Relaxed);
                    let claimed = ClaimedTask(active.clone());

                    tokio::spawn(async move {
                        let _claimed = claimed;
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        {
                            let mut guard = cancel_map.write().await;
                            guard.insert(task.id.clone(), cancel_tx.clone());
                        }

                        tokio::select! {
                            biased;
                            _ = stopped.changed() => {}
                            _ = crate::diagnostics::task(&db_clone, &task, Box::pin(execute_task(
                                db_clone.clone(), replay_clone, storage_clone, registry_clone,
                                client_clone, task.clone(), cancel_rx, ark_clone,permit,
                            ))) => {}
                        }

                        let _ = completed.send(task.id.clone());
                        wake_queue.notify_one();
                        let mut guard = cancel_map.write().await;
                        if guard
                            .get(&task.id)
                            .is_some_and(|current| current.same_channel(&cancel_tx))
                        {
                            guard.remove(&task.id);
                        }
                    });
                }
                Ok(None) => {
                    drop(permit);
                    tokio::select! {
                        _ = notify.notified() => {}
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown_rx.changed() => break,
                    }
                }
                Err(err) => {
                    drop(permit);
                    tracing::error!(%err, "failed to claim queued task");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = shutdown_rx.changed() => break,
                    }
                }
            }
        }
    });

    TaskWorkerHandle {
        active: activity,
        dispatch: dispatch.abort_handle(),
        cancellation_loop: cancellation_loop.abort_handle(),
        ark: site,
        notify: queue,
        completions,
        cancellation_notify,
        cancellations: signals,
        shutdown_tx,
        permits: slots,
        active_limit,
    }
}
