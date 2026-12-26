use super::{
    files, probe_media,
    probes::{Directory, StorageProbe, full_storage},
};
use beeftv_db::Database;
use beeftv_media::r2;
use beeftv_tasks::worker::TaskWorkerHandle;
use chrono::Utc;
use serde::Serialize;
use serde_json::{Value, json};
use std::{env, path::Path, time::Duration};
use tokio::time::timeout;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Runtime {
    pub worker_running: bool,
    pub worker_draining: bool,
    pub executing_tasks: usize,
    pub assistant_generation: u64,
    pub desktop: bool,
}

impl Runtime {
    pub fn snapshot(worker: &TaskWorkerHandle, assistant_generation: u64, desktop: bool) -> Self {
        Self {
            worker_running: worker.is_running(),
            worker_draining: worker.is_draining(),
            executing_tasks: worker.active_tasks(),
            assistant_generation,
            desktop,
        }
    }
}

type Check = (&'static str, &'static str);
fn check(id: &str, title: &str, (status, detail): Check, cases: &[&str]) -> Value {
    json!({"id":id,"title":title,"status":status,"detail":detail,"cases":cases})
}
fn scratch(dir: Directory) -> Check {
    match dir {
        Directory::Ready => ("pass", "已完成目录内临时文件的写入和清理。"),
        Directory::Absent => ("warning", "目录尚未创建，可通过修复创建。"),
        Directory::Memory => ("skipped", "当前为内存工作区，无需本地目录。"),
        Directory::Repaired => ("repaired", "已创建缺失目录，并验证写入和清理。"),
        Directory::Failed => ("error", "目录不可用，请检查文件冲突、链接和权限。"),
    }
}

fn storage_checks(p: StorageProbe) -> Vec<Value> {
    let workspace = match (p.data, p.memory) {
        (false, _) => (
            "error",
            "工作区不可写。请检查磁盘连接和访问权限，保留原有数据目录。",
        ),
        (_, true) => ("pass", "内存工作区读写正常。"),
        _ => ("pass", "当前工作区目录可访问。"),
    };
    let write = match (p.data, p.memory) {
        (false, _) => (
            "error",
            "工作区写入验证未通过，请检查空间、权限和只读设置。",
        ),
        (_, true) => ("pass", "已在内存数据库中写入、读取并回滚临时记录。"),
        _ => ("pass", "已完成临时文件写入、同步、读回和清理。"),
    };
    let resource = match (p.storage, p.resources) {
        (false, _) => (
            "error",
            "资源目录缺失、被占用或不可写。请核对磁盘和工作区目录。",
        ),
        (_, Directory::Memory) => ("skipped", "内存工作区未配置本地资源目录。"),
        (_, Directory::Absent) => ("skipped", "暂无本地资源，首次保存时会创建资源目录。"),
        _ => ("pass", "已在资源目录内验证写入、同步、读回和清理。"),
    };
    let disk = match p.available {
        Some(n) if n < 1 << 30 => ("warning", "可用空间不足 1 GB，下载或保存大文件可能失败。"),
        Some(_) => ("pass", "可用空间至少为 1 GB。"),
        None if p.memory => ("skipped", "内存工作区不使用本地磁盘。"),
        None => ("unknown", "无法读取剩余空间。"),
    };
    vec![
        check("workspace", "本地存储", workspace, &["ENV-0007"]),
        check("storage-write", "存储写入", write, &["ENV-0009"]),
        check("storage", "资源存储", resource, &["ENV-0007", "ENV-0009"]),
        check(
            "disk-space",
            "磁盘剩余空间",
            disk,
            &["ENV-0009", "ENV-0022"],
        ),
        check(
            "directory-tmp",
            "临时文件目录",
            scratch(p.tmp),
            &["ENV-0006", "ENV-0046"],
        ),
        check(
            "directory-downloads",
            "组件下载目录",
            scratch(p.downloads),
            &["ENV-0006", "ENV-0046"],
        ),
    ]
}

fn optional_storage(root: &Path) -> Check {
    if root == Path::new(":memory:") {
        return ("skipped", "内存工作区未配置对象存储。");
    }
    match files::config_file(root, "reference-storage.json") {
        Ok(false) => return ("skipped", "未配置对象存储。"),
        Ok(true) if files::config_file(root, ".settings-key").is_ok() => {}
        _ => return ("error", "无法安全读取对象存储配置。"),
    }
    match r2::load_config(root) {
        Ok(c) if !c.enabled => ("skipped", "未启用对象存储。"),
        Ok(c) if c.validate().is_ok() => (
            "pass",
            "本地对象存储配置可解密并通过格式检查，未测试远端连通性。",
        ),
        _ => (
            "error",
            "对象存储配置无效或无法解密，请核对原工作区密钥与备份。",
        ),
    }
}

fn depth(root: &Path) -> Check {
    let model = "models/video-depth-anything-small/v1/checkpoints/video_depth_anything_vits.pth";
    if root == Path::new(":memory:") {
        return ("skipped", "内存工作区未配置深度模型。");
    }
    match files::file_info(root, model) {
        Ok(info) if info.len() == 116440756 => {
            ("pass", "可选模型的本地文件大小与清单一致，未加载模型。")
        }
        Err("missing") => ("skipped", "尚未安装可选深度模型。"),
        _ => ("warning", "本地模型文件大小异常或不可访问。"),
    }
}

pub async fn environment(db: &Database, runtime: &Runtime, repair: bool) -> Value {
    let root = db.data_dir().to_owned();
    let config = tokio::task::spawn_blocking(move || (optional_storage(&root), depth(&root)));
    let (storage, media, schema, config) = tokio::join!(
        full_storage(db, repair),
        probe_media(),
        timeout(Duration::from_secs(2), db.migration_report()),
        timeout(Duration::from_secs(2), config)
    );
    let mut checks = storage_checks(storage);
    let unknown = ("unknown", "检查未完成，请稍后再试。");
    let (remote, model) = config
        .ok()
        .and_then(Result::ok)
        .unwrap_or((unknown, unknown));
    let database = match schema {
        Ok(Ok(s)) if s.runtime_ready() => ("pass", "数据库可读取，迁移版本和结构已就绪。"),
        Ok(Ok(_)) => ("error", "数据库结构或迁移版本尚未就绪。"),
        _ => ("error", "无法读取数据库。"),
    };
    let proxy = if [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ]
    .iter()
    .any(|key| env::var_os(key).is_some_and(|v| !v.is_empty()))
    {
        ("pass", "检测到代理环境变量，未测试外网连通性。")
    } else {
        ("skipped", "未检测到代理环境变量，未测试外网连通性。")
    };
    let worker = if runtime.worker_draining {
        ("warning", "任务进程正在关闭，已停止接收新任务。")
    } else if runtime.worker_running {
        ("pass", "任务派发和撤销处理均在运行。")
    } else {
        ("error", "任务派发或撤销进程已退出。")
    };
    let assistant = if runtime.assistant_generation > 0 {
        ("pass", "助手运行时已初始化，未发起模型请求。")
    } else {
        ("error", "助手运行时尚未初始化。")
    };
    let tool = |ok| {
        if ok {
            ("pass", "工具可执行且版本命令成功。")
        } else {
            ("warning", "无法执行版本检查，部分媒体处理功能可能不可用。")
        }
    };
    checks.extend([
        check("database", "SQLite 数据库", database, &[]),
        check("reference-storage", "对象存储配置", remote, &[]),
        check("task-worker", "后台任务", worker, &[]),
        check("assistant-runtime", "助手运行时", assistant, &[]),
        check(
            "media-tool",
            "视频处理工具",
            tool(media.ffmpeg),
            &["ENV-0014", "ENV-0015", "ENV-0016"],
        ),
        check(
            "ffprobe",
            "媒体检测工具",
            tool(media.ffprobe),
            &["ENV-0014", "ENV-0015"],
        ),
        check(
            "depth-model",
            "可选深度模型",
            model,
            &["ENV-0011", "ENV-0046"],
        ),
        check("proxy", "代理环境", proxy, &["ENV-0010", "ENV-0011"]),
    ]);
    let catalog: Value = serde_json::from_str(include_str!(
        "../../../../../backend/internal/environment/cases.json"
    ))
    .expect("environment cases");
    json!({"checkedAt":Utc::now().to_rfc3339(),"os":env::consts::OS,"arch":env::consts::ARCH,
        "catalog":catalog,"checks":checks,"runtime":runtime})
}
