//! 仅在内存中解包。归档路径用于查表，不会传给文件系统。
use super::{AppError, Bytes, Value, invalid, media};
use crate::routes_team_projects::validate_json_keys;
use serde::{Deserialize, de};
use std::{
    collections::{HashMap, HashSet},
    io::{Cursor, Read},
};
use zip::ZipArchive;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct File {
    storage_key: String,
    path: String,
    mime_type: String,
    bytes: usize,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Project {
    pub project: Value,
    files: Vec<File>,
    #[serde(default)]
    pub drawing_documents: Vec<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    app: String,
    version: u32,
    projects: Vec<Project>,
    #[serde(default, rename = "exportedAt")]
    _exported_at: String,
    #[serde(default)]
    folders: Vec<Value>,
    #[serde(default)]
    skipped_files: Vec<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sidecar {
    version: u32,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    document: Value,
    files: Vec<File>,
}

pub(super) struct Archive {
    pub projects: Vec<Project>,
    pub assets: Vec<Value>,
    pub has_assets: bool,
    pub media: Vec<media::Input>,
}

fn parse<T: de::DeserializeOwned>(raw: &[u8]) -> Result<T, AppError> {
    if !validate_json_keys(raw) {
        return Err(invalid());
    }
    serde_json::from_slice(raw).map_err(|_| invalid())
}

fn extract(bytes: Bytes) -> Result<HashMap<String, Vec<u8>>, AppError> {
    // zip 按名称索引，重复同名条目会折叠，需与目录声明的总条目数核对。
    let tail = &bytes[bytes.len().saturating_sub(22 + u16::MAX as usize)..];
    let end = tail
        .windows(22)
        .enumerate()
        .rev()
        .find_map(|(i, block)| {
            (block.starts_with(b"PK\x05\x06")
                && i + 22 + usize::from(u16::from_le_bytes([block[20], block[21]])) == tail.len())
            .then_some(block)
        })
        .ok_or_else(invalid)?;
    let expected = usize::from(u16::from_le_bytes([end[10], end[11]]));
    if !(1..=256).contains(&expected) {
        return Err(invalid());
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| invalid())?;
    if zip.len() != expected {
        return Err(invalid());
    }
    let mut files = HashMap::new();
    let mut bytes = 0;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| invalid())?;
        let name = entry.name().to_owned();
        let size = entry.size();
        if !entry.is_file()
            || entry.enclosed_name().is_none()
            || name.contains(['\\', '\0', ':'])
            || name.split('/').any(|s| matches!(s, "" | "." | ".."))
            || size > 8 << 20
            || bytes + size > 10 << 20
            || entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000))
        {
            return Err(invalid());
        }
        let mut buf = Vec::with_capacity(size as usize);
        entry
            .take(size + 1)
            .read_to_end(&mut buf)
            .map_err(|_| invalid())?;
        if buf.len() as u64 != size || files.insert(name, buf).is_some() {
            return Err(invalid());
        }
        bytes += size;
    }
    Ok(files)
}

#[derive(Default)]
struct Files {
    raw: HashMap<String, Vec<u8>>,
    used: HashSet<String>,
    media: Vec<media::Input>,
    total: usize,
}
impl Files {
    fn add(&mut self, file: &File, asset: bool) -> Result<(), AppError> {
        let Some((kind, id)) = file.storage_key.split_once(':') else {
            return Err(invalid());
        };
        if id.is_empty()
            || file.bytes == 0
            || !(kind == "resource"
                || !asset
                    && matches!(kind, "image" | "audio" | "video")
                    && file.mime_type.starts_with(&format!("{kind}/")))
        {
            return Err(invalid());
        }
        self.read(
            &file.storage_key,
            &file.path,
            &file.mime_type,
            Some(file.bytes),
        )
    }

    fn read(
        &mut self,
        key: &str,
        path: &str,
        mime: &str,
        size: Option<usize>,
    ) -> Result<(), AppError> {
        let data = self.raw.get(path).ok_or_else(invalid)?;
        if key.len() > 1000
            || data.is_empty()
            || data.len() > 4 << 20
            || size.is_some_and(|v| v != data.len())
        {
            return Err(invalid());
        }
        self.used.insert(path.to_owned());
        if let Some(previous) = self.media.iter().find(|f| f.key == key) {
            if previous.mime != mime || previous.data != *data {
                return Err(invalid());
            }
            return Ok(());
        }
        self.total += data.len();
        if self.total > 8 << 20 || self.media.len() >= 64 {
            return Err(invalid());
        }
        self.media.push(media::Input::parse(key, mime, data)?);
        Ok(())
    }
}

pub(super) fn unpack(bytes: Bytes) -> Result<Archive, AppError> {
    let mut files = Files {
        raw: extract(bytes)?,
        ..Default::default()
    };
    let manifest: Manifest = parse(&files.raw.remove("projects.json").ok_or_else(invalid)?)?;
    if manifest.app != "infinite-canvas"
        || manifest.version != 4
        || !manifest.folders.is_empty()
        || !manifest.skipped_files.is_empty()
        || !(1..=8).contains(&manifest.projects.len())
    {
        return Err(invalid());
    }
    let mut drawings = Vec::new();
    for project in &manifest.projects {
        for file in &project.files {
            files.add(file, false)?;
        }
        if project.drawing_documents.len() > 200 {
            return Err(invalid());
        }
        for doc in &project.drawing_documents {
            media::check_drawing(doc)?;
            if let Some(path) = doc["previewPath"].as_str().filter(|v| !v.is_empty()) {
                files.read(&format!("drawing-preview:{path}"), path, "image/png", None)?;
            }
            if !doc["generationRender"].is_null() {
                let path = doc["generationRender"]["path"]
                    .as_str()
                    .ok_or_else(invalid)?;
                files.read(&format!("drawing-render:{path}"), path, "image/png", None)?;
            }
            drawings.push(doc);
        }
    }
    let mut assets = Vec::new();
    let has_assets = files.raw.contains_key("team-assets.json");
    if let Some(raw) = files.raw.remove("team-assets.json") {
        let data: Sidecar = parse(&raw)?;
        if data.version != 1 || data.assets.len() > 64 {
            return Err(invalid());
        }
        for asset in data.assets {
            for file in &asset.files {
                files.add(file, true)?;
            }
            assets.push(asset.document);
        }
    }
    for (path, raw) in files.raw {
        if files.used.contains(&path) {
            continue;
        }
        if path.starts_with("projects/")
            && path.contains("/drawings/")
            && path.ends_with(".json")
            && drawings.contains(&&parse::<Value>(&raw)?)
        {
            continue;
        }
        return Err(invalid());
    }
    Ok(Archive {
        projects: manifest.projects,
        assets,
        has_assets,
        media: files.media,
    })
}
