//! 文本任务 SSE 递增事件游标回放中心（1:1 对应原 `backend/internal/textreplay`）。
//!
//! 内存治理：
//! - 对已关闭的任务流记录 `closed_at`，按 TTL（10 分钟）与数量上限（最多保留 128 个已关闭流）自动淘汰，防长期运行 OOM。
//! - 进程重启后的历史续传由数据库 `task_text_delta` 表承接。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, RwLock};

const MAX_CLOSED_STREAMS: usize = 128;
const CLOSED_STREAM_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TextEvent {
    pub id: u64,
    pub event: String,
    pub data: String,
}

struct TaskStreamState {
    next_id: u64,
    events: Vec<TextEvent>,
    closed: bool,
    closed_at: Option<Instant>,
    tx: broadcast::Sender<TextEvent>,
}

impl TaskStreamState {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            next_id: 1,
            events: Vec::new(),
            closed: false,
            closed_at: None,
            tx,
        }
    }
}

#[derive(Clone, Default)]
pub struct TextReplayHub {
    streams: Arc<RwLock<HashMap<String, TaskStreamState>>>,
}

impl TextReplayHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn evict_stale_closed(streams: &mut HashMap<String, TaskStreamState>) {
        let now = Instant::now();
        streams.retain(|_, st| match st.closed_at {
            Some(closed_at) => now.duration_since(closed_at) < CLOSED_STREAM_TTL,
            None => true,
        });

        let closed_count = streams.values().filter(|st| st.closed).count();
        if closed_count <= MAX_CLOSED_STREAMS {
            return;
        }
        let mut closed_keys: Vec<(String, Instant)> = streams
            .iter()
            .filter_map(|(k, st)| st.closed_at.map(|t| (k.clone(), t)))
            .collect();
        closed_keys.sort_by_key(|(_, t)| *t);
        let to_remove = closed_count - MAX_CLOSED_STREAMS;
        for (k, _) in closed_keys.into_iter().take(to_remove) {
            streams.remove(&k);
        }
    }

    /// 追加一条增量事件，返回分配的递增事件 ID。
    pub async fn append(
        &self,
        task_id: &str,
        event: impl Into<String>,
        data: impl Into<String>,
    ) -> u64 {
        let mut guard = self.streams.write().await;
        Self::evict_stale_closed(&mut guard);
        let state = guard
            .entry(task_id.to_string())
            .or_insert_with(TaskStreamState::new);
        let id = state.next_id;
        state.next_id += 1;
        let item = TextEvent {
            id,
            event: event.into(),
            data: data.into(),
        };
        state.events.push(item.clone());
        let _ = state.tx.send(item);
        id
    }

    /// 标记任务流已结束并广播 `done` 事件。
    pub async fn close(&self, task_id: &str, data: impl Into<String>) -> u64 {
        let mut guard = self.streams.write().await;
        let state = guard
            .entry(task_id.to_string())
            .or_insert_with(TaskStreamState::new);
        let id = state.next_id;
        state.next_id += 1;
        state.closed = true;
        state.closed_at = Some(Instant::now());
        let item = TextEvent {
            id,
            event: "done".to_string(),
            data: data.into(),
        };
        state.events.push(item.clone());
        let _ = state.tx.send(item);
        Self::evict_stale_closed(&mut guard);
        id
    }

    /// 获取 `id > after` 的历史事件快照以及实时订阅接收器；若内存已无记录则返回 `(vec![], None)` 或订阅。
    pub async fn subscribe(
        &self,
        task_id: &str,
        after: u64,
    ) -> (Vec<TextEvent>, Option<broadcast::Receiver<TextEvent>>) {
        let mut guard = self.streams.write().await;
        Self::evict_stale_closed(&mut guard);
        let state = guard
            .entry(task_id.to_string())
            .or_insert_with(TaskStreamState::new);
        let backlog: Vec<TextEvent> = state
            .events
            .iter()
            .filter(|e| e.id > after)
            .cloned()
            .collect();
        let rx = if state.closed {
            None
        } else {
            Some(state.tx.subscribe())
        };
        (backlog, rx)
    }

    /// 仅查看内存中是否已有该任务的事件历史（不创建空流条目）。
    pub async fn peek_backlog(&self, task_id: &str, after: u64) -> Option<(Vec<TextEvent>, Option<broadcast::Receiver<TextEvent>>)> {
        let guard = self.streams.read().await;
        let state = guard.get(task_id)?;
        let backlog: Vec<TextEvent> = state
            .events
            .iter()
            .filter(|e| e.id > after)
            .cloned()
            .collect();
        let rx = if state.closed {
            None
        } else {
            Some(state.tx.subscribe())
        };
        Some((backlog, rx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn monotonic_cursor_and_closed_stream_eviction() {
        let hub = TextReplayHub::new();
        let id1 = hub.append("task-1", "delta", r#"{"text":"你好"}"#).await;
        let id2 = hub.append("task-1", "delta", r#"{"text":"世界"}"#).await;
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);

        let (backlog, rx) = hub.subscribe("task-1", 1).await;
        assert_eq!(backlog.len(), 1);
        assert_eq!(backlog[0].id, 2);
        assert!(rx.is_some());

        let id3 = hub.close("task-1", r#"{"status":"succeeded"}"#).await;
        assert_eq!(id3, 3);

        let (backlog2, rx2) = hub.subscribe("task-1", 2).await;
        assert_eq!(backlog2.len(), 1);
        assert_eq!(backlog2[0].event, "done");
        assert!(rx2.is_none());

        // 超过 MAX_CLOSED_STREAMS 时应自动淘汰旧已关闭流
        for i in 0..(MAX_CLOSED_STREAMS + 10) {
            hub.close(&format!("closed-{i}"), r#"{"status":"succeeded"}"#)
                .await;
        }
        assert!(hub.peek_backlog("task-1", 0).await.is_none());
    }
}
