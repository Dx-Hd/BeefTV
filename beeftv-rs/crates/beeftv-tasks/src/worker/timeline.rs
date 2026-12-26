//! 时间线按任务快照重新编译并复核素材。只执行本地固定滤镜，取消或超时会终止 FFmpeg。
mod graph;
mod media;

use super::{Database, LocalResourceStore, TaskRow, TaskRunError, transcription};
use beeftv_core::timeline::{compile, render_sources};
use beeftv_db::{models::ResourceRow, repo, repo_timeline as timeline};
use beeftv_media::probe::MediaMetadata;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use tokio::{
    fs,
    sync::{Semaphore, watch},
};
use uuid::Uuid;

type Check<T> = Result<T, TaskRunError>;
static RENDER_SLOT: Semaphore = Semaphore::const_new(1);

fn fail(message: &str) -> TaskRunError {
    TaskRunError::failed("TIMELINE_RENDER_FAILED", message)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    duration_ms: i64,
    output: Output,
    segments: Vec<Clip>,
    audio: Vec<Clip>,
    #[serde(default)]
    subtitle_srt: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    width: i64,
    height: i64,
    fps: i64,
    sample_rate: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Clip {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    source_id: String,
    #[serde(default)]
    source_start_ms: i64,
    start_ms: i64,
    duration_ms: i64,
    volume: f64,
    #[serde(default)]
    fade_in_ms: i64,
    #[serde(default)]
    fade_out_ms: i64,
    #[serde(default)]
    muted: bool,
}
struct Media {
    name: String,
    demuxer: Option<&'static str>,
    facts: MediaMetadata,
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        if std::fs::remove_dir_all(&self.0).is_err() {
            tracing::warn!("未能清除本次时间线渲染缓存");
        }
    }
}

async fn progress(db: &Database, task: &TaskRow, stage: &str, n: i64) -> Check<()> {
    if repo::update_task_progress(db.pool(), &task.id, stage, n, None)
        .await
        .map_err(|_| fail("写入渲染进度失败"))?
    {
        Ok(())
    } else {
        Err(TaskRunError::Cancelled)
    }
}

struct Job {
    plan: Plan,
    sources: Vec<Value>,
    signature: String,
    previous: Option<ResourceRow>,
    _work: Scratch,
    output: Option<(PathBuf, MediaMetadata)>,
}

async fn prepare(
    db: &Database,
    task: &TaskRow,
    input: &Value,
    store: &LocalResourceStore,
) -> Check<Job> {
    if task.provider != "local"
        || task.model != "ffmpeg"
        || !input["sources"].is_null()
        || input["projectId"].as_str().unwrap_or("").trim() != task.project_id.trim()
    {
        return Err(fail("时间线缺少可信的渲染快照"));
    }
    let value = compile(input).map_err(fail)?;
    let sources = render_sources(&value).map_err(fail)?;
    let mut plan: Plan = serde_json::from_value(value).map_err(|_| fail("时间线计划不可读"))?;
    for clip in &mut plan.audio {
        clip.kind = "audio".into();
    }
    if let Some(saved) = input.get("renderSources")
        && saved.as_array() != Some(&sources)
    {
        return Err(fail("时间线素材标识与原计划不一致"));
    }

    progress(db, task, "准备媒体…", 10).await?;
    let rows = {
        let mut tx = db
            .pool()
            .begin()
            .await
            .map_err(|_| fail("渲染素材读取失败"))?;
        let rows = timeline::validate_in(&mut tx, &task.user_id, &task.project_id, &sources)
            .await
            .map_err(|_| fail("时间线项目或素材已不可用"))?;
        tx.commit().await.map_err(|_| fail("渲染素材读取失败"))?;
        rows
    };
    let signature = timeline::source_hash(&rows);
    if input
        .get("renderSourceHash")
        .is_some_and(|hash| hash != signature.as_str())
    {
        return Err(fail("排队期间素材发生变化，请重新导出"));
    }

    let previous =
        repo::resource_by_upload_key(db.pool(), &task.user_id, &timeline::artifact_key(&task.id))
            .await
            .map_err(|_| fail("读取渲染回执失败"))?;
    // 新任务的媒体和成功状态原子提交，不允许用普通上传伪造当次渲染的结果。
    if previous.is_some() && input.get("renderSourceHash").is_some() {
        return Err(fail("渲染产物标识冲突，请重新导出"));
    }
    let path = db.data_dir().join(format!(".timeline-{}", Uuid::new_v4()));
    fs::create_dir(&path)
        .await
        .map_err(|_| fail("无法创建渲染临时目录"))?;
    let work = Scratch(path);
    let output = if let Some(old) = previous.as_ref().filter(|r| r.status == "ready") {
        if old.kind != "video" || old.mime_type != "video/mp4" {
            return Err(fail("旧渲染回执不匹配"));
        }
        let file = work.0.join("existing.mp4");
        media::write_source(db, store, old, &file).await?;
        let facts = media::verify(&file, &plan).await?;
        if old.duration_ms != facts.duration_ms {
            return Err(fail("旧渲染回执时长异常"));
        }
        None
    } else {
        let mut files = BTreeMap::new();
        for (i, (id, row)) in rows.iter().enumerate() {
            files.insert(id.clone(), media::source(db, store, row, &work.0, i).await?);
        }
        progress(db, task, "正在渲染…", 30).await?;
        graph::render(&plan, &files, &work.0).await?;
        let output = work.0.join("render.mp4");
        let facts = media::verify(&output, &plan).await?;
        Some((output, facts))
    };
    progress(db, task, "写入资源…", 85).await?;
    Ok(Job {
        plan,
        sources,
        signature,
        previous,
        _work: work,
        output,
    })
}

pub(super) async fn run(
    db: &Database,
    task: &TaskRow,
    input: &Value,
    storage: &LocalResourceStore,
    cancel: &mut watch::Receiver<bool>,
) -> Check<()> {
    if *cancel.borrow() {
        return Err(TaskRunError::Cancelled);
    }
    let render = async {
        let _permit = RENDER_SLOT
            .acquire()
            .await
            .map_err(|_| fail("时间线渲染服务不可用"))?;
        prepare(db, task, input, storage).await
    };
    let job = tokio::select! {
        biased;
        _=cancel.changed()=>return Err(TaskRunError::Cancelled),
        result=tokio::time::timeout(Duration::from_secs(3600),render)=>result.map_err(|_|fail("渲染超时，请缩短时间线"))??,
    };
    if *cancel.borrow() {
        return Err(TaskRunError::Cancelled);
    }
    // 发布后不能在状态提交与清理之间被取消。事务内 UPDATE 检查任务仍运行。
    media::publish(db, task, storage, job).await
}
