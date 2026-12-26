use super::*;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(super) const MAX_UPLOAD: usize = 48 << 20;
pub(super) const MAX_PACKAGE: usize = 64 << 20;
const FILE_MAX: usize = 16 << 20;
const ITEMS: usize = 2048;

pub(super) fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        "tgz"
    } else {
        "beeftv-plugin"
    }
}

pub(super) fn relative(path: &str) -> Result<&str> {
    checked_path(path, false)
}

fn checked_path(path: &str, include_dotfiles: bool) -> Result<&str> {
    let clean = path.strip_prefix("./").unwrap_or(path);
    if clean.is_empty()
        || clean.len() > 768
        || clean.contains(['\\', ':', '?', '#', '%'])
        || clean.chars().any(char::is_control)
        || clean.split('/').count() > 24
        || clean.split('/').any(|s| {
            let lower = s.to_ascii_lowercase();
            s.is_empty()
                || s == "."
                || s == ".."
                || (!include_dotfiles && s.starts_with('.'))
                || s.trim() != s
                || s.ends_with('.')
                || matches!(lower.as_str(), "node_modules" | ".git")
                || matches!(
                    lower.split('.').next().unwrap_or_default(),
                    "con"
                        | "prn"
                        | "aux"
                        | "nul"
                        | "com1"
                        | "com2"
                        | "com3"
                        | "com4"
                        | "com5"
                        | "com6"
                        | "com7"
                        | "com8"
                        | "com9"
                        | "lpt1"
                        | "lpt2"
                        | "lpt3"
                        | "lpt4"
                        | "lpt5"
                        | "lpt6"
                        | "lpt7"
                        | "lpt8"
                        | "lpt9"
                )
        })
    {
        return Err(invalid());
    }
    Ok(clean)
}

pub(super) fn json_file(raw: &[u8]) -> Result<Value> {
    if raw.is_empty() || raw.len() > 512 << 10 || !beeftv_providers::client::validate_json_keys(raw)
    {
        return Err(invalid());
    }
    serde_json::from_slice(raw).map_err(|_| invalid())
}

fn read_file(reader: impl Read, max: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    reader
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > max {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) fn regular(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if meta.is_symlink() || (!meta.is_dir() && !meta.is_file()) {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Directory junctions are reparse points even when not marked as symlinks.
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.is_file() && meta.nlink() != 1 {
            return Err(invalid());
        }
    }
    Ok(meta)
}

pub(super) fn rooted(root: &Path, name: &str) -> Result<PathBuf> {
    let mut file = root.to_path_buf();
    regular(root)?;
    for component in relative(name)?.split('/') {
        file.push(component);
        regular(&file)?;
    }
    if !file
        .canonicalize()
        .map_err(|_| invalid())?
        .starts_with(root.canonicalize().map_err(|_| invalid())?)
    {
        return Err(invalid());
    }
    Ok(file)
}

pub(super) fn read(root: &Path, name: &str, max: usize) -> Result<Vec<u8>> {
    let file = rooted(root, name)?;
    if !file.is_file() {
        return Err(invalid());
    }
    read_file(fs::File::open(file).map_err(|_| invalid())?, max)
}

#[derive(Default)]
pub(super) struct Files {
    pub entries: BTreeMap<String, Vec<u8>>,
    names: BTreeSet<String>,
    total: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tree {
    Source,
    Installed,
    Go,
}
impl Files {
    /// 目录来源没有原始归档。只将校验过的插件文件写入可再次安装的 npm 包。
    pub fn pack(&self) -> Result<Vec<u8>> {
        let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(compressed);
        for (name, body) in &self.entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_data(&mut header, format!("package/{name}"), body.as_slice())
                .map_err(AppError::internal)?;
        }
        let bytes = archive
            .into_inner()
            .map_err(AppError::internal)?
            .finish()
            .map_err(AppError::internal)?;
        if bytes.len() > MAX_PACKAGE {
            return Err(invalid());
        }
        Ok(bytes)
    }
    fn add(&mut self, name: &str, reader: impl Read) -> Result<()> {
        self.add_checked(relative(name)?, reader)
    }
    fn add_checked(&mut self, name: &str, reader: impl Read) -> Result<()> {
        if self.entries.len() >= ITEMS || !self.names.insert(name.to_lowercase()) {
            return Err(invalid());
        }
        let data = read_file(reader, FILE_MAX.min(MAX_PACKAGE - self.total))?;
        self.total += data.len();
        self.entries.insert(name.to_owned(), data);
        Ok(())
    }

    pub fn zip(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_UPLOAD {
            return Err(invalid());
        }
        let mut files = Self::default();
        let mut archive = ZipArchive::new(Cursor::new(data)).map_err(|_| invalid())?;
        if archive.is_empty() || archive.len() > 256 {
            return Err(invalid());
        }
        for i in 0..archive.len() {
            let entry = archive.by_index(i).map_err(|_| invalid())?;
            let name = entry.name().to_owned();
            if entry.is_symlink() || entry.size() > FILE_MAX as u64 {
                return Err(invalid());
            }
            if entry.is_dir() {
                relative(name.trim_end_matches('/'))?;
                continue;
            }
            files.add(&name, entry)?;
        }
        if !files.entries.contains_key("manifest.json") {
            return Err(invalid());
        }
        Ok(files)
    }

    pub fn tar(data: &[u8], subdir: &str) -> Result<Self> {
        if data.len() > MAX_PACKAGE {
            return Err(invalid());
        }
        let prefix = if subdir.is_empty() {
            String::new()
        } else {
            format!("{}/", relative(subdir)?)
        };
        let mut files = Self::default();
        let mut archive =
            tar::Archive::new(GzDecoder::new(data).take((MAX_PACKAGE + (4 << 20)) as u64));
        let mut root = String::new();
        for (n, result) in archive.entries().map_err(|_| invalid())?.enumerate() {
            let entry = result.map_err(|_| invalid())?;
            if n >= ITEMS || entry.size() > FILE_MAX as u64 {
                return Err(invalid());
            }
            let path = entry.path_bytes();
            let path = std::str::from_utf8(&path).map_err(|_| invalid())?;
            let kind = entry.header().entry_type();
            if !kind.is_dir() && !kind.is_file() {
                return Err(invalid());
            }
            let raw = path
                .strip_prefix("./")
                .unwrap_or(path)
                .trim_end_matches('/');
            if raw.is_empty() && kind.is_dir() {
                continue;
            }
            let (first, rest) = raw.split_once('/').unwrap_or((raw, ""));
            relative(first)?;
            if root.is_empty() {
                root = first.to_owned();
            }
            if first != root {
                return Err(invalid());
            }
            if kind.is_dir() {
                continue;
            }
            if rest
                .split('/')
                .any(|s| s == ".." || s == "." || s.is_empty())
            {
                return Err(invalid());
            }
            if let Some(rel) = rest.strip_prefix(&prefix) {
                if rel.split('/').any(|s| s.starts_with('.')) {
                    continue;
                }
                let rel = rel.to_owned();
                files.add(&rel, entry)?;
            }
        }
        if !files.entries.contains_key("package.json") {
            return Err(invalid());
        }
        Ok(files)
    }

    pub fn read_dir(root: &Path) -> Result<Self> {
        Self::scan(root, Tree::Source)
    }

    pub fn read_go(root: &Path) -> Result<Self> {
        Self::scan(root, Tree::Go)
    }

    fn scan(root: &Path, mode: Tree) -> Result<Self> {
        let mut files = Self::default();
        let mut todo = vec![root.to_path_buf()];
        regular(root)?;
        let mut count = 0;
        while let Some(dir) = todo.pop() {
            for entry in fs::read_dir(dir).map_err(|_| invalid())? {
                count += 1;
                if count > ITEMS {
                    return Err(invalid());
                }
                let path = entry.map_err(|_| invalid())?.path();
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(invalid)?;
                let meta = regular(&path)?;
                if mode != Tree::Installed
                    && meta.is_dir()
                    && matches!(name, ".git" | "node_modules")
                {
                    continue;
                }
                if name.contains('\\') {
                    return Err(invalid());
                }
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| invalid())?
                    .to_str()
                    .ok_or_else(invalid)?
                    .replace('\\', "/");
                if mode == Tree::Source && name.starts_with('.') {
                    continue;
                }
                checked_path(&rel, mode == Tree::Go)?;
                if meta.is_dir() {
                    todo.push(path);
                } else {
                    files.add_checked(&rel, fs::File::open(&path).map_err(|_| invalid())?)?;
                }
            }
        }
        Ok(files)
    }

    pub fn digest(&self) -> String {
        // 与 Go hashPluginPackageDir 的路径排序和 NUL 分隔完全一致。
        let mut hash = Sha256::new();
        for (name, data) in &self.entries {
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update(data);
            hash.update([0]);
        }
        hex::encode(hash.finalize())
    }

    /// 安装与恢复使用同一套内容寻址规则。已有版本只校验，不覆盖或合并。
    pub fn materialize(
        &self,
        parent: &Path,
        digest: &str,
        create: bool,
    ) -> Result<(PathBuf, bool)> {
        if digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !regular(parent)?.is_dir()
        {
            return Err(invalid());
        }
        let dir = parent.join(digest);
        match fs::symlink_metadata(&dir) {
            Ok(_) => {
                if Self::scan(&dir, Tree::Installed)?.entries != self.entries {
                    return Err(invalid());
                }
                return Ok((dir, false));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {}
            Err(_) => return Err(invalid()),
        }
        let stage = parent.join(format!(".stage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&stage).map_err(AppError::internal)?;
        if let Err(e) = self.write_to(&stage).and_then(|_| {
            if fs::symlink_metadata(&dir).is_ok() {
                return Err(invalid());
            }
            fs::rename(&stage, &dir).map_err(AppError::internal)
        }) {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
        Ok((dir, true))
    }

    fn write_to(&self, dir: &Path) -> Result<()> {
        for (name, data) in &self.entries {
            let path = dir.join(relative(name)?);
            fs::create_dir_all(path.parent().ok_or_else(invalid)?).map_err(AppError::internal)?;
            let mut file = fs::File::create_new(path).map_err(AppError::internal)?;
            file.write_all(data).map_err(AppError::internal)?;
            file.sync_all().map_err(AppError::internal)?;
        }
        Ok(())
    }

    pub fn descriptor(&self, npm: bool) -> Result<(Value, Vec<String>)> {
        let package = json_file(
            self.entries
                .get(if npm { "package.json" } else { "manifest.json" })
                .ok_or_else(invalid)?,
        )?;
        let mut manifest = if npm {
            let mut m = match &package["beeftv"] {
                Value::Null => json!({}),
                v if v.is_object() => v.clone(),
                _ => return Err(invalid()),
            };
            let name = strval(&package["name"]);
            if name.is_empty() {
                return Err(invalid());
            }
            if strval(&m["apiVersion"]).is_empty() {
                m["apiVersion"] = json!("beeftv.plugin/v3");
            }
            if strval(&m["id"]).is_empty() {
                m["id"] = json!(name.trim_start_matches('@').replacen('/', "-", 1));
            }
            if strval(&m["name"]).is_empty() {
                let display_name = strval(&m["displayName"]);
                m["name"] = json!(if display_name.is_empty() {
                    name
                } else {
                    display_name
                });
            }
            for f in ["version", "description", "author"] {
                if m[f].is_null() {
                    m[f] = package[f].clone();
                }
            }
            if m["author"].is_object() {
                m["author"] = m["author"]["name"].clone();
            }
            m
        } else {
            package.clone()
        };
        normalize(&mut manifest)?;
        let mut skill_dirs = vec![];
        for key in ["skills", "extensions"] {
            if !items(&package["pi"][key]).is_empty() {
                manifest["contributes"][key] = package["pi"][key].clone();
            }
            if items(&manifest["contributes"][key]).is_empty()
                && self
                    .entries
                    .keys()
                    .any(|k| k.starts_with(&format!("{key}/")))
            {
                manifest["contributes"][key] = json!([key]);
            }
            for item in items(&manifest["contributes"][key]) {
                let rel = relative(strval(item))?;
                if !self
                    .entries
                    .keys()
                    .any(|k| k.starts_with(&format!("{rel}/")) || key == "extensions" && k == rel)
                {
                    return Err(invalid());
                }
                if key == "skills" {
                    skill_dirs.push(rel.to_string());
                }
            }
        }
        for file in std::iter::once(&manifest["client"]).chain(
            items(&manifest["contributes"]["providers"])
                .iter()
                .map(|p| &p["module"]),
        ) {
            if file.is_null() {
                continue;
            }
            let path = relative(strval(file))?;
            if !(path.ends_with(".js") || path.ends_with(".mjs"))
                || !self.entries.contains_key(path)
            {
                return Err(invalid());
            }
        }
        if strval(&manifest["documentation"]).is_empty()
            && let Some(readme) = self
                .entries
                .get("README.md")
                .filter(|b| b.len() <= 256 << 10)
        {
            manifest["documentation"] = json!(String::from_utf8_lossy(readme));
        }
        Ok((manifest, skill_dirs))
    }
}

pub(super) fn manifest_zip(raw: &[u8]) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "manifest.json",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .map_err(AppError::internal)?;
    zip.write_all(raw).map_err(AppError::internal)?;
    Ok(zip.finish().map_err(AppError::internal)?.into_inner())
}
