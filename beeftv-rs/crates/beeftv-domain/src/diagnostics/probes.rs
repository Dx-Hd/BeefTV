use beeftv_db::{Database, repo_diagnostics as db};
use beeftv_media::{ffmpeg, storage::LocalResourceStore};
use std::{
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use uuid::Uuid;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Directory {
    Ready,
    Repaired,
    Absent,
    Memory,
    #[default]
    Failed,
}
impl Directory {
    fn writable(self) -> bool {
        matches!(self, Self::Ready | Self::Repaired)
    }
}

#[derive(Default)]
pub struct StorageProbe {
    pub data: bool,
    pub storage: bool,
    pub temporary: bool,
    pub(super) memory: bool,
    pub(super) tmp: Directory,
    pub(super) downloads: Directory,
    pub(super) resources: Directory,
    pub(super) available: Option<u64>,
}

#[derive(Default)]
pub struct MediaProbe {
    pub ffmpeg: bool,
    pub ffprobe: bool,
}

pub(super) fn ordinary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}
fn writable(path: &Path, flush: bool) -> bool {
    let name = path.join(format!(".beeftv-probe-{}", Uuid::new_v4().simple()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let Ok(mut file) = options.open(&name) else {
        return false;
    };
    let mut test = || -> std::io::Result<bool> {
        file.write_all(b"beeftv")?;
        if flush {
            file.sync_data()?;
        }
        file.rewind()?;
        let mut bytes = [0; 6];
        file.read_exact(&mut bytes)?;
        Ok(&bytes == b"beeftv")
    };
    let result = test().unwrap_or(false);
    drop(file);
    fs::remove_file(name).is_ok() && result
}
fn directory(path: &Path, repair: bool, flush: bool) -> Directory {
    let mut created = false;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !repair {
                return Directory::Absent;
            }
            match fs::create_dir(path) {
                Ok(()) => created = true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Directory::Failed,
            }
            let Ok(m) = fs::symlink_metadata(path) else {
                return Directory::Failed;
            };
            m
        }
        Err(_) => return Directory::Failed,
    };
    if !ordinary(&meta) || !meta.is_dir() || meta.permissions().readonly() || !writable(path, flush)
    {
        return Directory::Failed;
    }
    if created {
        Directory::Repaired
    } else {
        Directory::Ready
    }
}
fn inspect(root: &Path, repair: bool, full: bool) -> StorageProbe {
    if !directory(root, false, full).writable() {
        return StorageProbe::default();
    }
    let resources = directory(LocalResourceStore::from_data_dir(root).root(), false, full);
    let tmp = directory(&root.join("tmp"), repair, full);
    let downloads = if full || repair {
        directory(&root.join("downloads"), repair, full)
    } else {
        Directory::Absent
    };
    let available = if full {
        fs2::available_space(root).ok()
    } else {
        None
    };
    StorageProbe {
        data: true,
        storage: resources.writable(),
        temporary: tmp.writable() || tmp == Directory::Absent,
        memory: false,
        tmp,
        downloads,
        resources,
        available,
    }
}

async fn run(db: &Database, repair: bool, full: bool) -> StorageProbe {
    if db.data_dir() == Path::new(":memory:") {
        let ok = db::memory_writable(db.pool()).await.unwrap_or(false);
        return StorageProbe {
            data: ok,
            storage: ok,
            temporary: ok,
            memory: true,
            tmp: Directory::Memory,
            downloads: Directory::Memory,
            resources: Directory::Memory,
            available: None,
        };
    }
    let root = db.data_dir().to_owned();
    let mut state = tokio::task::spawn_blocking(move || inspect(&root, repair, full))
        .await
        .unwrap_or_default();
    if state.resources == Directory::Absent {
        // 新工作区还没有资源目录。已有本机对象时，目录丢失必须判为不可用。
        state.storage = state.data && matches!(db::storage_in_use(db.pool()).await, Ok(false));
    }
    state
}

/// 高频就绪检查只读写几个字节，完整环境检查再执行同步落盘和磁盘容量探测。
pub async fn probe_storage(db: &Database, repair: bool) -> StorageProbe {
    timeout(Duration::from_millis(850), run(db, repair, false))
        .await
        .unwrap_or_default()
}
pub(super) async fn full_storage(db: &Database, repair: bool) -> StorageProbe {
    timeout(Duration::from_secs(2), run(db, repair, true))
        .await
        .unwrap_or_default()
}

async fn executable(path: Option<PathBuf>, expected: &str) -> bool {
    let Some(path) = path else {
        return false;
    };
    let run = async {
        if !tokio::fs::metadata(&path).await.ok()?.is_file() {
            return None;
        }
        use std::process::Stdio;
        let mut cmd = Command::new(path);
        cmd.arg("-version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = cmd.spawn().ok()?;
        let mut out = vec![];
        child
            .stdout
            .take()?
            .take(64 * 1024)
            .read_to_end(&mut out)
            .await
            .ok()?;
        Some(child.wait().await.ok()?.success() && out.starts_with(expected.as_bytes()))
    };
    matches!(
        timeout(Duration::from_millis(1500), run).await,
        Ok(Some(true))
    )
}

pub async fn probe_media() -> MediaProbe {
    let (ffmpeg, ffprobe) = tokio::join!(
        executable(ffmpeg::resolve_ffmpeg().ok(), "ffmpeg version "),
        executable(ffmpeg::resolve_ffprobe().ok(), "ffprobe version "),
    );
    MediaProbe { ffmpeg, ffprobe }
}
