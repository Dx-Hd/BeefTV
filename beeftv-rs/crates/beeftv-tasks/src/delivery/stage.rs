use super::{MAX_REMOTE_MEDIA_BYTES as LIMIT, picture};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use beeftv_db::{Database, models::TaskRow};
use beeftv_media::{
    ffmpeg,
    probe::{self, MediaMetadata},
    storage::{LocalResourceStore, StreamingWriter},
};
use beeftv_providers::plugin_runtime::MediaOutput;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

pub(crate) struct Stage {
    id: String,
    pub file: StreamingWriter,
}
pub(crate) struct Verified {
    pub id: String,
    pub file: StreamingWriter,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
}

impl Stage {
    pub(crate) async fn new(
        store: &LocalResourceStore,
        task: &TaskRow,
        out: &MediaOutput,
    ) -> Option<Self> {
        let id = Uuid::new_v4().to_string();
        let file = store
            .begin_stream_write(&task.user_id, &id, None, Some(&out.mime_type))
            .await
            .ok()?;
        Some(Self { id, file })
    }
    pub(crate) async fn inline(&mut self, b64: &str) -> Option<()> {
        let mut raw = b64.trim();
        if raw.starts_with("data:") {
            raw = raw.split_once(',')?.1.trim();
        }
        let mut parts = raw.as_bytes().chunks(64 * 1024).peekable();
        while let Some(chunk) = parts.next() {
            if parts.peek().is_some() && chunk.contains(&b'=') {
                return None;
            }
            let data = STANDARD
                .decode(chunk)
                .or_else(|_| STANDARD_NO_PAD.decode(chunk))
                .ok()?;
            if self.file.written().checked_add(data.len())? > LIMIT {
                return None;
            }
            self.file.write_chunk(&data).await.ok()?;
        }
        Some(())
    }

    pub(crate) async fn validate(
        mut self,
        db: &Database,
        store: &LocalResourceStore,
        task: &TaskRow,
        out: &MediaOutput,
        mime: &str,
    ) -> Option<Verified> {
        if !(1..=LIMIT).contains(&self.file.written()) {
            return None;
        }
        let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
        if mime.starts_with("text/")
            || matches!(mime.as_str(), "application/json" | "application/xml")
            || mime.ends_with("+json")
        {
            return None;
        }
        self.file.flush().await.ok()?;
        let upscale = crate::worker::team_media::is_personal_upscale(task);
        let (mime, width, height, duration_ms) = if out.kind == "image" {
            let _slot = ffmpeg::transcode_permit().await;
            let (detected, width, height) = picture::file(self.file.staged_path()).await?;
            if upscale {
                let input: serde_json::Value = serde_json::from_str(&task.input_json).ok()?;
                if input["mode"] != "image"
                    || detected != format!("image/{}", input["upscale"]["format"].as_str()?)
                    || !matches!(detected.as_str(), "image/png" | "image/jpeg" | "image/webp")
                {
                    return None;
                }
            }
            (detected, i64::from(width), i64::from(height), 0)
        } else if matches!(out.kind.as_str(), "video" | "audio") {
            let video = out.kind == "video";
            let (detected, meta) = if upscale {
                if !video {
                    return None;
                }
                let _slot = ffmpeg::transcode_permit().await;
                let meta = crate::worker::team_media::finish_video_upscale(
                    db,
                    store,
                    task,
                    &mut self.file,
                )
                .await?;
                ("video/mp4".to_owned(), meta)
            } else {
                inspect(self.file.staged_path(), video, &mime, &out.mime_type).await?
            };
            let width = if meta.width > 0 {
                i64::from(meta.width)
            } else {
                out.width
            };
            let height = if meta.height > 0 {
                i64::from(meta.height)
            } else {
                out.height
            };
            let duration = if meta.duration_ms > 0 {
                meta.duration_ms
            } else {
                out.duration_ms
            };
            (detected, width, height, duration)
        } else {
            return None;
        };
        self.file.set_media_type(&mime);
        Some(Verified {
            id: self.id,
            file: self.file,
            width,
            height,
            duration_ms,
        })
    }
}

// Check MP4/MOV top-level boundaries even without FFprobe. A valid ftyp or a
// decodable first frame is insufficient when the transfer lost its final box.
async fn iso_complete(file: &mut tokio::fs::File, size: u64) -> Option<()> {
    let mut pos = 0;
    let (mut moov, mut mdat) = (false, false);
    for _ in 0..65536 {
        if pos == size {
            return (moov && mdat).then_some(());
        }
        file.seek(std::io::SeekFrom::Start(pos)).await.ok()?;
        let mut header = [0; 8];
        file.read_exact(&mut header).await.ok()?;
        let n = u32::from_be_bytes(header[..4].try_into().ok()?);
        let (length, overhead) = match n {
            0 => (size - pos, 8),
            1 => (file.read_u64().await.ok()?, 16),
            n => (u64::from(n), 8),
        };
        if length < overhead || length > size - pos {
            return None;
        }
        match &header[4..] {
            b"moov" if length > overhead + 8 => moov = true,
            b"mdat" if length > overhead => mdat = true,
            _ => {}
        }
        pos += length;
    }
    None
}

async fn inspect(
    path: &Path,
    video: bool,
    mime: &str,
    hint: &str,
) -> Option<(String, MediaMetadata)> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let size = file.metadata().await.ok()?.len();
    let mut head = vec![0; size.min(512) as usize];
    file.read_exact(&mut head).await.ok()?;
    if !video {
        let declared = if mime.is_empty() || mime == "application/octet-stream" {
            hint
        } else {
            mime
        };
        // Raw PCM has no container to probe. Keep the same explicit binary
        // contract as the speech adapter and reject disguised text/error pages.
        if matches!(declared, "audio/pcm" | "audio/l16") {
            return (size >= 2
                && size % 2 == 0
                && head
                    .iter()
                    .any(|b| b.is_ascii_control() && !b.is_ascii_whitespace()))
            .then(|| (declared.to_owned(), MediaMetadata::default()));
        }
    }
    if head.len() < 12 {
        return None;
    }
    let iso = matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free");
    if iso {
        iso_complete(&mut file, size).await?;
    }
    let magic = if video {
        if iso {
            Some("video/mp4")
        } else if head.starts_with(b"\x1a\x45\xdf\xa3") && size > 64 {
            Some("video/webm")
        } else if head.starts_with(b"RIFF") && &head[8..12] == b"AVI " {
            Some("video/x-msvideo")
        } else {
            None
        }
    } else if iso {
        Some("audio/mp4")
    } else if head.starts_with(b"RIFF") && &head[8..12] == b"WAVE" && size > 44 {
        let declared = u32::from_le_bytes(head[4..8].try_into().ok()?);
        if declared != u32::MAX && u64::from(declared) + 8 > size {
            return None;
        }
        Some("audio/wav")
    } else if head.starts_with(b"OggS") && size > 30 {
        Some("audio/ogg")
    } else if head.starts_with(b"fLaC") && size > 42 {
        Some("audio/flac")
    } else if head.starts_with(b"ID3") || head[0] == 255 && head[1] & 0xe0 == 0xe0 {
        if size < 32 {
            return None;
        }
        if head.starts_with(b"ID3") {
            let tag = head[6..10]
                .iter()
                .fold(0u64, |n, b| (n << 7) + u64::from(*b));
            if tag + 14 > size {
                return None;
            }
        }
        Some("audio/mpeg")
    } else {
        None
    };
    let result = if video {
        probe::probe_video(path).await
    } else {
        probe::probe_audio(path).await
    };
    let metadata = match result {
        Ok(m) if video && m.has_video && m.width > 0 && m.height > 0 => m,
        Ok(m) if !video && m.has_audio => m,
        Err(ffmpeg::MediaToolError::ToolNotFound) if magic.is_some() => MediaMetadata::default(),
        _ => return None,
    };
    let prefix = if video { "video/" } else { "audio/" };
    let mime = [mime, hint]
        .into_iter()
        .find(|v| {
            v.starts_with(prefix)
                && v.len() <= 96
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/+.-_".contains(&b))
        })
        .or(magic)?;
    Some((mime.to_owned(), metadata))
}
