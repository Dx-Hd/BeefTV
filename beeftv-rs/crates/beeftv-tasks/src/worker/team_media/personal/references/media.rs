//! 图片转码只允许从管道读取选定容器。不会把用户填写的地址或文件名交给 FFmpeg。
use super::*;
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn mime<'a>(kind: &str, hint: &'a str, bytes: &[u8]) -> &'a str {
    let iso = bytes.get(4..8) == Some(b"ftyp");
    if kind == "image" {
        if iso {
            match bytes.get(8..12) {
                Some(b"avif" | b"avis") => return "image/avif",
                Some(b"heic" | b"heix" | b"mif1" | b"msf1") => return "image/heic",
                _ => {}
            }
        }
        if let Ok(format) = image::guess_format(bytes) {
            return format.to_mime_type();
        }
    }
    if kind == "video" && iso {
        return if bytes.get(8..12) == Some(b"qt  ") {
            "video/quicktime"
        } else {
            "video/mp4"
        };
    }
    if kind == "audio" {
        if bytes.starts_with(b"ID3") {
            return "audio/mpeg";
        }
        if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
            return "audio/wav";
        }
        if bytes.starts_with(b"OggS") {
            return "audio/ogg";
        }
        if bytes.starts_with(b"fLaC") {
            return "audio/flac";
        }
    }
    match hint {
        "image/jpg" | "image/pjpeg" => "image/jpeg",
        "image/x-png" => "image/png",
        "image/x-bmp" => "image/bmp",
        "image/vnd.microsoft.icon" => "image/x-icon",
        "audio/mp3" => "audio/mpeg",
        "audio/wave" | "audio/x-wav" => "audio/wav",
        _ => hint,
    }
}

async fn decode(bytes: &[u8], format: &str, limit: usize) -> Run<Vec<u8>> {
    let ffmpeg = beeftv_media::ffmpeg::resolve_ffmpeg().map_err(|_| before())?;
    let mut cmd = tokio::process::Command::new(ffmpeg);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-threads",
            "1",
            "-max_pixels",
            "32000000",
            "-protocol_whitelist",
            "pipe",
            "-f",
            format,
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-map_metadata",
            "-1",
            "-threads",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "pipe:1",
        ]);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(|_| before())?;
    let mut input = child.stdin.take().ok_or_else(before)?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(before)?
        .take(limit as u64 + 1);
    let mut png = Vec::new();
    let write = async move {
        input.write_all(bytes).await.map_err(|_| before())?;
        Ok(())
    };
    let read = async {
        let n = output.read_to_end(&mut png).await.map_err(|_| before())?;
        if n > limit || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(before());
        }
        Ok(())
    };
    tokio::try_join!(write, read)?;
    if !child.wait().await.map_err(|_| before())?.success() {
        return Err(before());
    }
    Ok(png)
}

pub(super) async fn send(
    c: &Client<'_>,
    kind: &str,
    hint: &str,
    bytes: &[u8],
    proof: &str,
    limit: usize,
) -> Run<String> {
    if bytes.is_empty() || bytes.len() > limit {
        return Err(before());
    }
    let clean = hint
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mime = mime(kind, &clean, bytes);
    if !mime.starts_with(&format!("{kind}/")) || mime.chars().any(char::is_control) {
        return Err(before());
    }
    let container = match mime {
        "image/avif" | "image/heic" | "image/heif" => "mov",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        _ => return c.upload_bytes(kind, mime, bytes, proof, true).await,
    };
    if !proof.is_empty() && proof != format!("{:x}", Sha256::digest(bytes)) {
        return Err(before());
    }
    let png = tokio::time::timeout(Duration::from_secs(30), decode(bytes, container, limit))
        .await
        .map_err(|_| before())??;
    c.upload_bytes(kind, "image/png", &png, "", true).await
}

#[cfg(test)]
#[tokio::test]
async fn icon_is_converted_to_bounded_png() {
    if beeftv_media::ffmpeg::resolve_ffmpeg().is_err() {
        return;
    }
    let image = image::DynamicImage::new_rgba8(2, 2);
    let mut buffer = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    let png = buffer.into_inner();
    let mut ico = vec![0, 0, 1, 0, 1, 0, 2, 2, 0, 0, 1, 0, 32, 0];
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(&png);
    let encoded = decode(&ico, "ico", 10000)
        .await
        .unwrap_or_else(|_| panic!("图标转换失败"));
    let frame = image::load_from_memory(&encoded).unwrap();
    assert_eq!((frame.width(), frame.height()), (2, 2));
    assert!(decode(&ico, "ico", 8).await.is_err());
}
